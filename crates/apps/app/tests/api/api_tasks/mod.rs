//! Tasks composed-app tests, linked as one binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod api_tasks_files;
mod api_tasks_revalidate;
mod api_tasks_views;

#[allow(clippy::module_inception)]
mod api_tasks;
mod consumer;
mod fixture;
mod inbox;
mod jobs;
mod project_scope;
mod realtime;
