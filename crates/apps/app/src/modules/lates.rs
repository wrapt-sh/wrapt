//! The late handles the adapters share (ADR-0115, PL1b-2).
//!
//! Several modules register handles that are filled once the platform exists (an app factory) and
//! that other adapters read at registration time: the shell binds every module's proposal
//! gate, Loops reads Threads', Campaigns reads the CRM's. Instead of hand-passing them from one
//! adapter to the next in a hand-ordered `register_all`, the generated registration function
//! (`plugins_gen.rs`) creates one [`Lates`] before any adapter runs and every adapter has the
//! signature `register(app, late: &Lates)`: it stores the handle it creates and reads the ones
//! it needs. Registration order (the lock's `registration_order`) decides who may read what; a
//! read before the owner registered panics with the plugin named, at start-up, never later.

use std::sync::Mutex;

/// One handle an adapter stores and others read.
pub(crate) struct Slot<T> {
    owner: &'static str,
    cell: Mutex<Option<T>>,
}

impl<T: Clone> Slot<T> {
    fn new(owner: &'static str) -> Self {
        Self {
            owner,
            cell: Mutex::new(None),
        }
    }

    /// Stores the handle; the owner's adapter calls this once.
    pub(crate) fn set(&self, value: T) {
        *self
            .cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(value);
    }

    /// A clone of the handle.
    ///
    /// # Panics
    /// When the owner's adapter has not run yet: its plugin must come earlier in
    /// `registration_order`.
    #[track_caller]
    pub(crate) fn get(&self) -> T {
        self.cell
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| {
                panic!(
                    "the `{}` adapter has not registered yet; its plugin must come earlier in \
                     registration_order",
                    self.owner
                )
            })
    }
}

/// Every late handle the adapters share, created before any adapter runs.
pub(crate) struct Lates {
    /// Tasks' inbox cell is made here, before any adapter, so the shell builds without the Tasks
    /// adapter having run (PL7 Tasks): Tasks fills its dependencies in its own job factory, the
    /// shell fills the proposal gate.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) tasks: wrapt_tasks::LateTasks,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) ab: Slot<wrapt_ab::LateAb>,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) notes: Slot<super::notes::NotesLate>,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) boards: Slot<super::boards::BoardsLate>,
    pub(crate) threads: Slot<wrapt_threads::LateThreads>,
    pub(crate) loops: Slot<super::loops::LoopsLate>,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) meetings: Slot<wrapt_meetings::LateMeetings>,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) crm: Slot<wrapt_crm::LateCrm>,
    /// The Directory's handles: the CRM adapter asks them for its writer.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) directory: Slot<super::directory::DirectoryHandles>,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) campaigns: Slot<wrapt_campaigns::LateCampaigns>,
    #[cfg(feature = "bundled-plugins")]
    pub(crate) outreach: Slot<wrapt_outreach::LateOutreach>,
    /// Revenue's handles are made before the shell, which registers its proposal handlers and
    /// binds its proposal gate; Revenue itself registers last.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) revenue: super::revenue::RevenueLate,
    /// Analytics' tool cell: the shell registers its `product.event_definition` handler and
    /// binds the proposal gate, Analytics fills the service.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) product_tools: wrapt_analytics::LateProductTools,
    /// The `web` tools' cell: `web.define_event` files its proposals through the shell's gate.
    #[cfg(feature = "bundled-plugins")]
    pub(crate) web_tools: wrapt_web::LateWebTools,
}

impl Lates {
    /// Empty slots and fresh cells.
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(feature = "bundled-plugins")]
            tasks: wrapt_tasks::LateTasks::new(),
            #[cfg(feature = "bundled-plugins")]
            ab: Slot::new("ab"),
            #[cfg(feature = "bundled-plugins")]
            notes: Slot::new("notes"),
            #[cfg(feature = "bundled-plugins")]
            boards: Slot::new("boards"),
            threads: Slot::new("threads"),
            loops: Slot::new("loops"),
            #[cfg(feature = "bundled-plugins")]
            meetings: Slot::new("meetings"),
            #[cfg(feature = "bundled-plugins")]
            crm: Slot::new("crm"),
            #[cfg(feature = "bundled-plugins")]
            directory: Slot::new("directory"),
            #[cfg(feature = "bundled-plugins")]
            campaigns: Slot::new("campaigns"),
            #[cfg(feature = "bundled-plugins")]
            outreach: Slot::new("outreach"),
            #[cfg(feature = "bundled-plugins")]
            revenue: super::revenue::RevenueLate::default(),
            #[cfg(feature = "bundled-plugins")]
            product_tools: wrapt_analytics::LateProductTools::new(),
            #[cfg(feature = "bundled-plugins")]
            web_tools: wrapt_web::LateWebTools::new(),
        }
    }
}
