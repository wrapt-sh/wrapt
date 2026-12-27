//! The ad-spend import (CM6a, ADR-0108 as
//! amended): the mapping engine, staging and promotion of ad-report items into versioned days and
//! imported spend entries, the consumer, the request directory the connector asks, and the
//! schedule. The crate root re-exports only the registration items.

pub(crate) mod apply;
pub(crate) mod consumer;
pub(crate) mod directory;
pub(crate) mod emit;
pub(crate) mod mapping;
pub(crate) mod repo;
pub(crate) mod rest;
pub(crate) mod stage;
pub(crate) mod status;
pub(crate) mod summary;
pub(crate) mod tick;
