//! What the tests do with the counters.

use reqwest::Method;
use serde_json::{Value, json};

use crate::world::World;

impl World {
    pub(crate) async fn create(&self, name: &str) -> String {
        let counter = self
            .post("/counters", json!({"name": name, "project_id": null}))
            .await;
        counter["key"].as_str().unwrap().to_owned()
    }

    pub(crate) async fn add(&self, key: &str, amount: i64) {
        self.post(&format!("/counters/{key}:add"), json!({"amount": amount}))
            .await;
    }

    /// The number of a counter, `None` while it is not there.
    pub(crate) async fn value(&self, key: &str) -> Option<i64> {
        let (status, body) = self.call(Method::GET, "/counters", Value::Null).await;
        if status != 200 {
            return None;
        }
        body["items"].as_array()?.iter().find(|c| c["key"] == key)?["value"].as_i64()
    }

    pub(crate) async fn reaches(&self, key: &str, value: i64) {
        self.until(&format!("{key} is {value}"), async || {
            (self.value(key).await == Some(value)).then_some(())
        })
        .await;
    }
}
