//! Payload versioning and rolling deploys (plan D6): upcasting a stored payload to the newest
//! version this binary knows.

use serde_json::Value;

use crate::registry::{Events, UpcastError};

/// A payload after upcasting.
#[derive(Debug, Clone, PartialEq)]
pub struct Upcasted {
    /// The newest version this binary knows, or the stored version when the event is unknown.
    pub version: u16,
    /// The upgraded payload, or the stored payload unchanged when the event is unknown.
    pub payload: Value,
    /// `false` when the type is not registered, or the stored version is newer than this binary
    /// knows (a rolling deploy): the payload is returned unchanged.
    pub known: bool,
}

impl Events {
    /// Whether this binary knows `event_type` at `version`.
    pub(crate) fn knows(&self, event_type: &str, version: u16) -> bool {
        match self.registry.types.get(event_type) {
            Some(entry) => version != 0 && version <= entry.newest(),
            None => self.registry.others.get(event_type) == Some(&version),
        }
    }

    /// Upgrades `payload`, stored at `stored_version`, to the newest version of `event_type`.
    ///
    /// Each upcaster from `stored_version + 1` to the newest runs in order. An unregistered
    /// type, a version 0 or a version newer than this binary knows returns the payload unchanged
    /// with `known = false`. An event of another program
    /// ([`event_of_others`](crate::EventsBuilder::event_of_others)) is never changed.
    ///
    /// # Errors
    /// The failing upcaster's [`UpcastError`], prefixed with the type and the versions.
    pub fn upcast(
        &self,
        event_type: &str,
        stored_version: u16,
        payload: Value,
    ) -> Result<Upcasted, UpcastError> {
        let Some(entry) = self.registry.types.get(event_type) else {
            return Ok(Upcasted {
                version: stored_version,
                payload,
                known: self.knows(event_type, stored_version),
            });
        };
        let newest = entry.newest();
        if stored_version == 0 || stored_version > newest {
            return Ok(Upcasted {
                version: stored_version,
                payload,
                known: false,
            });
        }
        let mut payload = payload;
        for spec in entry
            .spec
            .versions
            .iter()
            .filter(|v| v.version > stored_version)
        {
            let upcast = spec.upcast.ok_or_else(|| {
                UpcastError::new(format!(
                    "{event_type}: version {} has no upcaster",
                    spec.version
                ))
            })?;
            payload = upcast(payload).map_err(|e| {
                UpcastError::new(format!(
                    "{event_type}: upcast from version {} to {} failed: {e}",
                    spec.version - 1,
                    spec.version
                ))
            })?;
        }
        Ok(Upcasted {
            version: newest,
            payload,
            known: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Emitter, EventSpec, ModuleEvents};
    use schemars::JsonSchema;
    use serde_json::json;
    use wrapt_db::Schema;

    #[derive(JsonSchema)]
    struct P {}

    fn rename_title(mut v: Value) -> Result<Value, UpcastError> {
        let title = v
            .get("title")
            .cloned()
            .ok_or_else(|| UpcastError::new("title is missing"))?;
        let o = v
            .as_object_mut()
            .ok_or_else(|| UpcastError::new("not an object"))?;
        o.remove("title");
        o.insert("name".into(), title);
        Ok(v)
    }

    fn add_flag(mut v: Value) -> Result<Value, UpcastError> {
        if let Some(o) = v.as_object_mut() {
            o.insert("flag".into(), json!(true));
        }
        Ok(v)
    }

    fn events() -> Events {
        Events::builder()
            .module(ModuleEvents {
                schema: Schema::new("gadgets"),
                module: "gadgets",
                emitter: Emitter::Module,
                events: vec![
                    EventSpec::new("gadgets.gadget.updated")
                        .version::<P>(1)
                        .version_upcast::<P>(2, rename_title)
                        .version_upcast::<P>(3, add_flag),
                ],
                describer: None,
            })
            .build()
            .unwrap()
    }

    /// Gadgets are another program here, whose events this one reads in version 2.
    #[test]
    fn an_event_of_another_program_is_known_in_the_version_that_is_read() {
        struct Nothing;
        impl crate::EventHandler for Nothing {
            fn handle<'a>(
                &'a self,
                _: &'a crate::HandlerCtx,
                _: &'a crate::Event,
            ) -> futures_core::future::BoxFuture<'a, Result<(), crate::HandlerError>> {
                Box::pin(async { Ok(()) })
            }
        }
        let updated = "gadgets.gadget.updated";
        let reader = || {
            let types = crate::EventFilter::Types(vec![updated]);
            crate::ConsumerSpec::new("widgets.gadgets", types, std::sync::Arc::new(Nothing))
        };
        // A name nobody has said anything about is a mistake.
        assert!(Events::builder().consumer(reader()).build().is_err());

        let there = Events::builder()
            .event_of_others(updated, 2)
            .consumer(reader())
            .build()
            .unwrap();
        for (version, known) in [(0, false), (1, false), (2, true), (3, false)] {
            let payload = json!({"title": "A"});
            let got = there.upcast(updated, version, payload.clone()).unwrap();
            assert_eq!(
                got,
                Upcasted {
                    version,
                    payload,
                    known
                }
            );
            assert_eq!(there.knows(updated, version), known);
        }
        assert!(!there.knows("gadgets.gadget.created", 2));

        // Where the module is, it has the last word.
        let here = Events::builder()
            .event_of_others(updated, 1)
            .module(events().registry.modules[0].clone())
            .build()
            .unwrap();
        assert!(here.knows(updated, 3));
    }

    #[test]
    fn upcasts_one_to_two_to_three_in_order() {
        let e = events();
        let got = e
            .upcast("gadgets.gadget.updated", 1, json!({"title": "A"}))
            .unwrap();
        assert_eq!(
            got,
            Upcasted {
                version: 3,
                payload: json!({"name": "A", "flag": true}),
                known: true
            }
        );
        let got = e
            .upcast("gadgets.gadget.updated", 2, json!({"name": "A"}))
            .unwrap();
        assert_eq!(got.payload, json!({"name": "A", "flag": true}));
        let got = e
            .upcast("gadgets.gadget.updated", 3, json!({"name": "A"}))
            .unwrap();
        assert_eq!(got.payload, json!({"name": "A"}));
        assert!(got.known && got.version == 3);
    }

    #[test]
    fn a_newer_version_is_returned_unchanged_and_unknown() {
        let p = json!({"anything": 1});
        let got = events()
            .upcast("gadgets.gadget.updated", 4, p.clone())
            .unwrap();
        assert_eq!(
            got,
            Upcasted {
                version: 4,
                payload: p,
                known: false
            }
        );
    }

    #[test]
    fn an_unknown_type_is_returned_unchanged_and_unknown() {
        let p = json!({"x": 1});
        let got = events()
            .upcast("gadgets.gadget.vanished", 1, p.clone())
            .unwrap();
        assert_eq!(
            got,
            Upcasted {
                version: 1,
                payload: p,
                known: false
            }
        );
    }

    #[test]
    fn a_failing_upcaster_is_an_error_naming_the_step() {
        let e = events()
            .upcast("gadgets.gadget.updated", 1, json!({"nope": 1}))
            .unwrap_err();
        let text = e.to_string();
        assert!(text.contains("gadgets.gadget.updated"), "{text}");
        assert!(text.contains("version 1 to 2"), "{text}");
        assert!(text.contains("title is missing"), "{text}");
    }
}
