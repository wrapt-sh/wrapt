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
    pub(crate) tasks: wrapt_tasks::LateTasks,
    pub(crate) ab: Slot<wrapt_ab::LateAb>,
    pub(crate) notes: Slot<super::notes::NotesLate>,
    pub(crate) boards: Slot<super::boards::BoardsLate>,
    pub(crate) threads: Slot<wrapt_threads::LateThreads>,
    pub(crate) loops: Slot<super::loops::LoopsLate>,
    pub(crate) meetings: Slot<wrapt_meetings::LateMeetings>,
    pub(crate) crm: Slot<wrapt_crm::LateCrm>,
    /// The Directory's handles: the CRM adapter asks them for its writer.
    pub(crate) directory: Slot<super::directory::DirectoryHandles>,
    pub(crate) campaigns: Slot<wrapt_campaigns::LateCampaigns>,
    pub(crate) outreach: Slot<wrapt_outreach::LateOutreach>,
    /// Revenue's handles are made before the shell, which registers its proposal handlers and
    /// binds its proposal gate; Revenue itself registers last.
    pub(crate) revenue: super::revenue::RevenueLate,
    /// Analytics' tool cell: the shell registers its `product.event_definition` handler and
    /// binds the proposal gate, Analytics fills the service.
    pub(crate) product_tools: wrapt_analytics::LateProductTools,
    /// The `web` tools' cell: `web.define_event` files its proposals through the shell's gate.
    pub(crate) web_tools: wrapt_web::LateWebTools,
}

impl Lates {
    /// Empty slots and fresh cells.
    pub(crate) fn new() -> Self {
        Self {
            tasks: wrapt_tasks::LateTasks::new(),
            ab: Slot::new("ab"),
            notes: Slot::new("notes"),
            boards: Slot::new("boards"),
            threads: Slot::new("threads"),
            loops: Slot::new("loops"),
            meetings: Slot::new("meetings"),
            crm: Slot::new("crm"),
            directory: Slot::new("directory"),
            campaigns: Slot::new("campaigns"),
            outreach: Slot::new("outreach"),
            revenue: super::revenue::RevenueLate::default(),
            product_tools: wrapt_analytics::LateProductTools::new(),
            web_tools: wrapt_web::LateWebTools::new(),
        }
    }
}
