//! writer-runner: runs the bsfg Content Writer's four stages for many drafts
//! at once. Laravel claims a stage and pushes it on Redis; this program runs
//! it and writes the result to the same `description_drafts` row the PHP jobs
//! did (bsfg spec/writer-runner.md).

pub mod config;
pub mod db;
pub mod php;
pub mod pipeline;
pub mod providers;
pub mod redis;
pub mod web;
pub mod writer;
