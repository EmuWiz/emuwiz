//! Exact interrupted-checkpoint repair. No filesystem mutation is implemented
//! here: success facts are checked with the existing read-only reconciler.
use super::*;
use crate::dat::rename_apply::reconcile::{RecoveryIssueKind, classify_entry};

#[derive(Clone, Copy)]
pub(super) enum PublicationFault {
    Exit(Event),
    Short(usize),
}
struct FaultIo(PublicationFault, u64, bool);
impl Io for FaultIo {
    fn event(&mut self, event: Event) -> io::Result<()> {
        if self.2 && matches!(self.0, PublicationFault::Exit(e) if event == e) {
            unsafe { libc::_exit(77) }
        }
        Ok(())
    }
    fn write(&mut self, f: &File, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.2 = offset >= self.1 && offset < self.1 + SLOT;
        if let PublicationFault::Short(limit) = self.0 {
            if self.2 {
                f.write_all_at(&bytes[..limit.min(bytes.len())], offset)?;
                f.sync_all()?;
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
            }
        }
        f.write_all_at(bytes, offset)
    }
}
impl Bridge {
    pub(super) fn repair_pending(&self, io: &mut impl Io) -> io::Result<()> {
        // Reuse the existing process-bound operation lease as well as Store's
        // namespace lease. No cached/inherited authority is newly accepted.
        self.store.bound()?;
        let _lease = crate::dat::rename_apply::journal_store::lease(
            &self.store.ticket.root,
            self.base.transaction_id(),
        )
        .map_err(fail)?;
        let s = self.store.scan(&self.base)?;
        if !s.stream.starts_with(&self.prefix.borrow()) {
            return Err(fail("restart evidence no longer extends trusted prefix"));
        }
        let Some((position, bytes)) = &s.pending else {
            return Ok(());
        };
        let n = self.base.transaction.entries.len() as u64;
        let (index, fact) = if *position < n * 7 {
            (
                *position / 7,
                Fact::from_tag((*position % 7 + 1) as u8).map_err(protocol)?,
            )
        } else if *position == n * 7 {
            (u64::MAX, Fact::Cancel)
        } else if *position == n * 7 + 1 {
            (u64::MAX, Fact::RollbackSeal)
        } else {
            return Err(fail("unsupported interrupted operation family"));
        };
        let previous = if s.stream.is_empty() {
            [0; 32]
        } else {
            s.stream[s.stream.len() - 32..].try_into().unwrap()
        };
        let expected = frame(&self.base, index, fact, previous);
        let payload = encoded(&expected);
        let prefix = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        if prefix > payload.len() || bytes[..prefix] != payload[..prefix] {
            return Err(fail(
                "interrupted record conflicts with approved authority or predecessor",
            ));
        }
        let mut proposed = s.stream.clone();
        proposed.extend(&expected);
        materialize(&self.base, &proposed, usize::MAX).map_err(protocol)?;
        // Never convert an unconfirmed completion record to a success receipt.
        // Paths are direct children of the pinned root; bound() verifies its
        // no-symlink ancestor chain before the existing classifier reads them.
        self.store.bound()?;
        let check = |i: usize, wanted| -> io::Result<()> {
            let actual = classify_entry(&self.base.transaction.entries[i], i);
            if actual.kind != wanted {
                return Err(fail(format!(
                    "pending checkpoint requires inspection: {}",
                    actual.detail
                )));
            }
            Ok(())
        };
        match fact {
            Fact::ApplyComplete => check(index as usize, RecoveryIssueKind::RenameConfirmed)?,
            Fact::UndoComplete => check(index as usize, RecoveryIssueKind::RenameDidNotHappen)?,
            Fact::NoMutation => {
                // If no intent ever existed, the transaction never acquired a
                // mutation window for this entry. Otherwise reconcile it.
                if s.facts.contains_key(&(index, Fact::ApplyIntent as u8)) {
                    check(index as usize, RecoveryIssueKind::RenameDidNotHappen)?;
                }
            }
            Fact::RollbackSeal => {
                let obs = materialize(&self.base, &s.stream, usize::MAX).map_err(protocol)?;
                for (i, state) in obs.entries.iter().enumerate() {
                    if *state == ObservedEntry::Undone {
                        check(i, RecoveryIssueKind::RenameDidNotHappen)?;
                    }
                }
            }
            _ => {} // intents/failures grant no success; core reconciles next.
        }
        self.store.publish(&self.base, &[(index, fact)], io)
    }
    pub(super) fn publish_checkpoint(&self, facts: &[(u64, Fact)]) -> io::Result<()> {
        if let Some((target, fault)) = *self.publication_fault.borrow() {
            if let Some((index, _)) = facts.iter().find(|(_, fact)| *fact == target) {
                let offset = self.store.layout.base_end + slot(&self.base, *index, target)? * SLOT;
                return self
                    .store
                    .publish(&self.base, facts, &mut FaultIo(fault, offset, false));
            }
        }
        self.store.publish(&self.base, facts, &mut Real)
    }
    pub(super) fn checkpoint_edge(&self, after: bool) {
        if !after {
            self.checkpoint_count.set(self.checkpoint_count.get() + 1);
        }
        if *self.checkpoint_fault.borrow() == Some((self.checkpoint_count.get(), after)) {
            unsafe { libc::_exit(76) }
        }
    }
}
