#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RequestNotificationKind {
    Approval,
    AttachmentConflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct RequestNotificationTarget {
    pub(crate) scope_id: u64,
    pub(crate) kind: RequestNotificationKind,
    pub(crate) id: u64,
}
