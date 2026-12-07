pub mod ai;
pub mod automations;
pub mod budget;
pub mod commands;
pub mod config;
pub mod discord;
pub mod documentation;
pub mod embeds;
pub mod engine;
pub mod images;
mod inspection;
pub mod jobs;
pub mod learning;
pub mod management;
pub mod member_actions;
mod mentions;
pub mod message_copy;
pub mod outbox;
pub mod panels;
pub mod security;
pub mod self_profile;
pub mod server_review;
pub mod snapshots;
pub mod store;
#[cfg(test)]
pub(crate) mod test_http;
pub mod ticket_ops;
pub mod tickets;
pub mod tools;
pub mod update_repair;
pub mod update_status;
pub mod updater;
pub mod welcome;

#[cfg(test)]
mod panels_tests;
#[cfg(test)]
mod productivity_tests;
