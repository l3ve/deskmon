mod analysis;
pub(in crate::assistant) mod replay;
mod store;
mod validation;
mod versions;
mod worker;

pub(in crate::assistant) use analysis::{Observation, RecordedTool};
pub(in crate::assistant) use worker::{capture_tools, schedule};

pub(super) use store::{Action, ReviewDetails, SkillEvolution, Store};

pub(super) fn manifest_revision(bytes: &[u8]) -> String {
    versions::revision(bytes)
}
