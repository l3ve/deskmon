use std::collections::HashSet;

pub(super) const REQUEST_NOTIFICATION_PREFIX: &str = "deskmon-request:";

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

impl RequestNotificationTarget {
    pub(super) fn notification_identifier(self, launch: u128) -> String {
        let kind = match self.kind {
            RequestNotificationKind::Approval => "approval",
            RequestNotificationKind::AttachmentConflict => "conflict",
        };
        format!(
            "{REQUEST_NOTIFICATION_PREFIX}{launch:x}:{}:{kind}:{}",
            self.scope_id, self.id
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RequestNotificationActivation {
    Open(RequestNotificationTarget),
    Expired,
}

impl RequestNotificationActivation {
    pub(super) fn from_response(identifier: &str, launch: u128, clicked: bool) -> Option<Self> {
        if !clicked {
            return None;
        }
        let identifier = identifier.strip_prefix(REQUEST_NOTIFICATION_PREFIX)?;
        let mut parts = identifier.split(':');
        let notification_launch = u128::from_str_radix(parts.next()?, 16).ok()?;
        let scope_id = parts.next()?.parse().ok()?;
        let kind = match parts.next()? {
            "approval" => RequestNotificationKind::Approval,
            "conflict" => RequestNotificationKind::AttachmentConflict,
            _ => return None,
        };
        let id = parts.next()?.parse().ok()?;
        if parts.next().is_some() {
            return None;
        }
        if notification_launch != launch {
            return Some(Self::Expired);
        }
        Some(Self::Open(RequestNotificationTarget { scope_id, kind, id }))
    }
}

#[derive(Default)]
pub(crate) struct RequestNotificationPolicy {
    offered: HashSet<RequestNotificationTarget>,
}

impl RequestNotificationPolicy {
    pub(crate) fn update(
        &mut self,
        both_views_hidden: bool,
        pending: impl IntoIterator<Item = RequestNotificationTarget>,
    ) -> Vec<RequestNotificationTarget> {
        let pending: Vec<_> = pending.into_iter().collect();
        self.offered.retain(|request| pending.contains(request));
        pending
            .into_iter()
            .filter(|request| both_views_hidden && self.offered.insert(*request))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RequestNotificationActivation, RequestNotificationKind, RequestNotificationPolicy,
        RequestNotificationTarget,
    };

    #[test]
    fn a_pending_request_posts_once_after_both_conversations_are_hidden() {
        let request = RequestNotificationTarget {
            scope_id: 2,
            kind: RequestNotificationKind::Approval,
            id: 7,
        };
        let mut policy = RequestNotificationPolicy::default();

        assert!(policy.update(false, [request]).is_empty());
        assert_eq!(policy.update(true, [request]), vec![request]);
        assert!(policy.update(true, [request]).is_empty());
        assert!(policy.update(false, [request]).is_empty());
        assert!(policy.update(true, [request]).is_empty());
    }

    #[test]
    fn notification_clicks_reveal_only_the_matching_request_in_the_same_launch() {
        let approval = RequestNotificationTarget {
            scope_id: 2,
            kind: RequestNotificationKind::Approval,
            id: 7,
        };
        let conflict = RequestNotificationTarget {
            kind: RequestNotificationKind::AttachmentConflict,
            ..approval
        };
        let other_scope = RequestNotificationTarget {
            scope_id: 3,
            ..approval
        };
        let mut policy = RequestNotificationPolicy::default();

        assert_eq!(policy.update(true, [approval]), vec![approval]);
        assert_eq!(policy.update(true, [approval, conflict]), vec![conflict]);
        assert_eq!(policy.update(true, [other_scope]), vec![other_scope]);

        for request in [approval, conflict, other_scope] {
            let notification = request.notification_identifier(4);
            assert_eq!(
                RequestNotificationActivation::from_response(&notification, 4, true),
                Some(RequestNotificationActivation::Open(request))
            );
            assert_eq!(
                RequestNotificationActivation::from_response(&notification, 5, true),
                Some(RequestNotificationActivation::Expired)
            );
        }
    }

    #[test]
    fn dismissing_a_request_notification_leaves_the_request_pending() {
        let request = RequestNotificationTarget {
            scope_id: 1,
            kind: RequestNotificationKind::Approval,
            id: 1,
        };
        let notification = request.notification_identifier(1);
        let mut policy = RequestNotificationPolicy::default();

        assert_eq!(policy.update(true, [request]), vec![request]);
        assert_eq!(
            RequestNotificationActivation::from_response(&notification, 1, false),
            None
        );
        assert_eq!(
            RequestNotificationActivation::from_response("ordinary-notification", 1, true),
            None
        );
        assert!(policy.update(true, [request]).is_empty());
        assert_eq!(
            RequestNotificationActivation::from_response(&notification, 1, true),
            Some(RequestNotificationActivation::Open(request))
        );
    }
}
