//! Single-writer element workset borrow leases for collaborative PIG authoring.

use std::collections::BTreeMap;

use aecr_pig::{ActorId, NodeId};
use serde::{Deserialize, Serialize};

use crate::error::SyncError;

/// Exclusive single-writer borrow lease held on a PIG node by an authoring actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorrowLease {
    /// Actor currently holding the exclusive write lease.
    pub owner: ActorId,
    /// UTC timestamp in nanoseconds when the lease was acquired.
    pub acquired_utc_ns: u64,
}

/// Pending request from an actor to borrow a node currently leased by another actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorrowRequest {
    /// Actor requesting exclusive edit access.
    pub requester: ActorId,
    /// Target PIG node identifier.
    pub node_id: NodeId,
    /// UTC timestamp in milliseconds when the request was submitted.
    pub requested_at_ms: u64,
    /// Human-readable reason explaining why the borrow is needed.
    pub reason: String,
}

/// Registry tracking per-node exclusive borrow leases to enforce single-writer edit discipline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorksetRegistry {
    leases: BTreeMap<NodeId, BorrowLease>,
    #[serde(default)]
    requests: Vec<BorrowRequest>,
}

impl WorksetRegistry {
    /// Creates an empty [`WorksetRegistry`] with no active leases.
    pub fn new() -> Self {
        Self::default()
    }

    /// Acquires an exclusive borrow lease on `node` for `actor`.
    ///
    /// Succeeds idempotently if `actor` already holds the lease on `node`, and fails with
    /// [`SyncError::ElementBorrowed`] if another actor currently holds it.
    pub fn acquire(
        &mut self,
        node: NodeId,
        actor: ActorId,
        timestamp_utc_ns: u64,
    ) -> Result<(), SyncError> {
        if let Some(existing) = self.leases.get(&node) {
            if existing.owner != actor {
                return Err(SyncError::ElementBorrowed {
                    node,
                    owner: existing.owner.clone(),
                });
            }
            return Ok(());
        }
        self.leases.insert(
            node,
            BorrowLease {
                owner: actor,
                acquired_utc_ns: timestamp_utc_ns,
            },
        );
        Ok(())
    }

    /// Atomically checks editability and acquires leases on all `nodes` for `actor`.
    pub fn acquire_batch(
        &mut self,
        nodes: &[NodeId],
        actor: &ActorId,
        timestamp_utc_ns: u64,
    ) -> Result<(), SyncError> {
        self.check_editable(nodes, actor)?;
        for &node in nodes {
            self.leases.entry(node).or_insert_with(|| BorrowLease {
                owner: actor.clone(),
                acquired_utc_ns: timestamp_utc_ns,
            });
        }
        Ok(())
    }

    /// Releases `actor`'s borrow lease on `node`, returning an error if owned by another actor.
    pub fn release(&mut self, node: NodeId, actor: &ActorId) -> Result<(), SyncError> {
        self.ensure_node_editable(node, actor)?;
        self.leases.remove(&node);
        Ok(())
    }

    /// Releases every borrow lease currently held by `actor` and returns the released node IDs.
    pub fn release_all_for(&mut self, actor: &ActorId) -> Vec<NodeId> {
        let mut released = Vec::new();
        self.leases.retain(|&node, lease| {
            if lease.owner == *actor {
                released.push(node);
                false
            } else {
                true
            }
        });
        released
    }

    /// Returns the actor currently holding a borrow lease on `node`, if any.
    #[inline]
    pub fn owner_of(&self, node: NodeId) -> Option<&ActorId> {
        self.leases.get(&node).map(|lease| &lease.owner)
    }

    /// Returns the full [`BorrowLease`] metadata for `node`, if borrowed.
    #[inline]
    pub fn lease_of(&self, node: NodeId) -> Option<&BorrowLease> {
        self.leases.get(&node)
    }

    /// Returns an ordered view of all active borrow leases keyed by [`NodeId`].
    #[inline]
    pub fn leases(&self) -> &BTreeMap<NodeId, BorrowLease> {
        &self.leases
    }

    /// Checks that none of `nodes` is currently borrowed by an actor other than `actor`.
    pub fn check_editable(&self, nodes: &[NodeId], actor: &ActorId) -> Result<(), SyncError> {
        for &node in nodes {
            self.ensure_node_editable(node, actor)?;
        }
        Ok(())
    }

    fn ensure_node_editable(&self, node: NodeId, actor: &ActorId) -> Result<(), SyncError> {
        if let Some(lease) = self.leases.get(&node)
            && lease.owner != *actor
        {
            return Err(SyncError::ElementBorrowed {
                node,
                owner: lease.owner.clone(),
            });
        }
        Ok(())
    }

    /// Enqueues a [`BorrowRequest`] for `node_id` on behalf of `requester`.
    ///
    /// If `requester` already has a pending request for `node_id`, its timestamp and reason are
    /// updated in place instead of creating a duplicate entry.
    pub fn request_borrow(
        &mut self,
        requester: ActorId,
        node_id: NodeId,
        requested_at_ms: u64,
        reason: impl Into<String>,
    ) -> Result<BorrowRequest, SyncError> {
        let reason = reason.into();
        if let Some(existing) = self
            .requests
            .iter_mut()
            .find(|req| req.requester == requester && req.node_id == node_id)
        {
            existing.requested_at_ms = requested_at_ms;
            existing.reason = reason;
            return Ok(existing.clone());
        }
        let req = BorrowRequest {
            requester,
            node_id,
            requested_at_ms,
            reason,
        };
        self.requests.push(req.clone());
        Ok(req)
    }

    /// Returns all pending [`BorrowRequest`] entries in queue order.
    #[inline]
    pub fn pending_requests(&self) -> &[BorrowRequest] {
        &self.requests
    }

    /// Grants a pending [`BorrowRequest`] from `requester` for `node_id`, transferring the lease.
    ///
    /// Succeeds when `node_id` is currently unborrowed or leased by `granter`. Fails with
    /// [`SyncError::ElementBorrowed`] if another actor owns `node_id`, or
    /// [`SyncError::BorrowRequestNotFound`] if no matching request is queued.
    pub fn grant_request(
        &mut self,
        granter: &ActorId,
        requester: &ActorId,
        node_id: NodeId,
        timestamp_utc_ns: u64,
    ) -> Result<BorrowLease, SyncError> {
        self.ensure_node_editable(node_id, granter)?;

        let Some(pos) = self
            .requests
            .iter()
            .position(|req| req.requester == *requester && req.node_id == node_id)
        else {
            return Err(SyncError::BorrowRequestNotFound {
                node: node_id,
                requester: requester.clone(),
            });
        };
        self.requests.remove(pos);

        let lease = BorrowLease {
            owner: requester.clone(),
            acquired_utc_ns: timestamp_utc_ns,
        };
        self.leases.insert(node_id, lease.clone());
        Ok(lease)
    }

    /// Forcibly relinquishes any active borrow lease on `node_id` as an administrative override.
    ///
    /// Requires a non-empty `admin` actor identifier and non-empty `reason` for auditability.
    /// Returns the evicted [`BorrowLease`], or `None` if `node_id` was not leased.
    pub fn admin_force_relinquish(
        &mut self,
        admin: &ActorId,
        node_id: NodeId,
        reason: &str,
    ) -> Result<Option<BorrowLease>, SyncError> {
        if admin.as_str().trim().is_empty() {
            return Err(SyncError::InvalidAdminAction(
                "admin actor id must not be empty".to_owned(),
            ));
        }
        if reason.trim().is_empty() {
            return Err(SyncError::InvalidAdminAction(
                "force-relinquish reason must not be empty".to_owned(),
            ));
        }
        Ok(self.leases.remove(&node_id))
    }
}

#[cfg(test)]
mod tests {
    use aecr_pig::{ActorId, NodeId};

    use super::WorksetRegistry;
    use crate::error::SyncError;

    #[test]
    fn exclusive_borrow_blocks_second_actor_and_release_allows_handoff() -> Result<(), SyncError> {
        let mut registry = WorksetRegistry::new();
        let alice = ActorId::new("alice");
        let bob = ActorId::new("bob");

        registry.acquire(NodeId(10), alice.clone(), 1_000)?;
        assert_eq!(registry.owner_of(NodeId(10)), Some(&alice));
        assert_eq!(
            registry.lease_of(NodeId(10)).map(|l| l.acquired_utc_ns),
            Some(1_000)
        );

        // Same actor re-acquiring is idempotent and check_editable allows owner and unborrowed nodes.
        registry.acquire(NodeId(10), alice.clone(), 1_100)?;
        registry.check_editable(&[NodeId(10), NodeId(20)], &alice)?;

        // Second actor is blocked from acquiring, releasing, or editing NodeId(10).
        assert!(matches!(
            registry.acquire(NodeId(10), bob.clone(), 1_200),
            Err(SyncError::ElementBorrowed {
                node: NodeId(10),
                ref owner
            }) if owner == &alice
        ));
        assert!(matches!(
            registry.check_editable(&[NodeId(20), NodeId(10)], &bob),
            Err(SyncError::ElementBorrowed {
                node: NodeId(10),
                ref owner
            }) if owner == &alice
        ));
        assert!(matches!(
            registry.release(NodeId(10), &bob),
            Err(SyncError::ElementBorrowed {
                node: NodeId(10),
                ref owner
            }) if owner == &alice
        ));

        // Owner release allows clean handoff to Bob.
        registry.release(NodeId(10), &alice)?;
        assert_eq!(registry.owner_of(NodeId(10)), None);
        registry.acquire(NodeId(10), bob.clone(), 1_300)?;
        assert_eq!(registry.owner_of(NodeId(10)), Some(&bob));

        // release_all_for frees all leases held by Bob across multiple nodes.
        registry.acquire_batch(&[NodeId(11), NodeId(12)], &bob, 1_400)?;
        let released = registry.release_all_for(&bob);
        assert_eq!(released, vec![NodeId(10), NodeId(11), NodeId(12)]);
        assert!(registry.leases().is_empty());
        Ok(())
    }

    #[test]
    fn borrow_request_queue_grant_and_admin_force_relinquish() -> Result<(), SyncError> {
        let mut registry = WorksetRegistry::new();
        let alice = ActorId::new("alice");
        let bob = ActorId::new("bob");
        let carol = ActorId::new("carol");
        let admin = ActorId::new("bim-admin");

        registry.acquire(NodeId(42), alice.clone(), 1_000)?;

        // Bob queues a borrow request; re-requesting updates in place without duplicating.
        let req1 = registry.request_borrow(bob.clone(), NodeId(42), 5_000, "resize beam")?;
        assert_eq!(req1.node_id, NodeId(42));
        assert_eq!(registry.pending_requests().len(), 1);
        let req2 = registry.request_borrow(bob.clone(), NodeId(42), 6_000, "resize beam v2")?;
        assert_eq!(req2.requested_at_ms, 6_000);
        assert_eq!(req2.reason, "resize beam v2");
        assert_eq!(registry.pending_requests().len(), 1);

        // Non-owner Carol cannot grant Bob's request.
        assert!(matches!(
            registry.grant_request(&carol, &bob, NodeId(42), 7_000),
            Err(SyncError::ElementBorrowed {
                node: NodeId(42),
                ref owner
            }) if owner == &alice
        ));

        // Owner Alice grants Bob's request, transferring the lease and removing the queued request.
        let granted = registry.grant_request(&alice, &bob, NodeId(42), 7_500)?;
        assert_eq!(granted.owner, bob);
        assert_eq!(granted.acquired_utc_ns, 7_500);
        assert_eq!(registry.owner_of(NodeId(42)), Some(&bob));
        assert!(registry.pending_requests().is_empty());

        // Granting an absent request returns BorrowRequestNotFound.
        assert!(matches!(
            registry.grant_request(&bob, &carol, NodeId(42), 8_000),
            Err(SyncError::BorrowRequestNotFound {
                node: NodeId(42),
                ref requester
            }) if requester == &carol
        ));

        // Admin force-relinquish rejects empty admin or empty reason.
        assert!(matches!(
            registry.admin_force_relinquish(&ActorId::new("  "), NodeId(42), "offline"),
            Err(SyncError::InvalidAdminAction(_))
        ));
        assert!(matches!(
            registry.admin_force_relinquish(&admin, NodeId(42), "   "),
            Err(SyncError::InvalidAdminAction(_))
        ));

        // Valid admin force-relinquish evicts Bob's lease and returns it.
        let evicted = registry.admin_force_relinquish(&admin, NodeId(42), "actor disconnected")?;
        assert_eq!(evicted, Some(granted));
        assert_eq!(registry.owner_of(NodeId(42)), None);

        // Force-relinquish on an unborrowed node succeeds with None.
        assert_eq!(
            registry.admin_force_relinquish(&admin, NodeId(42), "cleanup")?,
            None
        );
        Ok(())
    }
}
