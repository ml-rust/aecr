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

/// Registry tracking per-node exclusive borrow leases to enforce single-writer edit discipline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorksetRegistry {
    leases: BTreeMap<NodeId, BorrowLease>,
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
        if let Some(existing) = self.leases.get(&node)
            && existing.owner != *actor
        {
            return Err(SyncError::ElementBorrowed {
                node,
                owner: existing.owner.clone(),
            });
        }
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
            if let Some(lease) = self.leases.get(&node)
                && lease.owner != *actor
            {
                return Err(SyncError::ElementBorrowed {
                    node,
                    owner: lease.owner.clone(),
                });
            }
        }
        Ok(())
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
}
