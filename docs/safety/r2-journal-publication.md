# R2 journal publication repair

Base: origin/main `4d1031f020e5769bc0a66dd82df6a16702756558`, freshly fetched on 2026-10-13.
Worktree: `/home/davedap/emuwiz-r2-journal-ownership-20261013`.
Branch: `fix/r2-journal-ownership-20261013`.
No matching active R2 worktree/branch or dirty implementation was found before creation. The Organisation candidate and review worktrees were not changed.

## Contract

A successful Apply has its own matching JSON journal and independent recovery snapshot. New IDs contain 128 bits of OS entropy, but atomic exclusive creation, not probability, owns the identity. Entropy failure aborts before a transaction can mutate ROMs.

`write_journal` now requires a mutable transaction. Its serialized ownership/revision receipt advances only after publication and directory synchronization. Callers must retain the returned handle or reload the journal; an older handle cannot checkpoint over a newer revision. Legacy JSON remains readable: a content digest binds the first migration to exactly the bytes read.

Per-transaction advisory leases cover the shared executor, rollback, reconciliation, exact resume, and outer directory-mutating adapters. Nested calls on the same thread share the lease. Other processes/threads fail closed. Persistent lease files are never unlinked by the protocol, and OS process death releases the lock. Recovery discovery takes the operation lease before inspecting a snapshot store, so GUI History polling cannot steal the checkpoint lock from a live Apply. Explicit unlock on normal release prevents an unrelated pre-exec child from extending a parent's lock through an inherited descriptor.

## Persistence

The canonical `<id>.json` remains ordinary JSON. A reserved `.r2-journal-<id>/` directory contains complete numbered snapshots and any displaced/pending evidence. Snapshots are independent copies, not hard links to the public file. Files are created exclusively with mode 0600.

Initial publication reserves the identity exclusively, writes and syncs a full snapshot, then publishes a fully written stage with Linux `RENAME_NOREPLACE`. A checkpoint:

1. Acquires the lease and store lock; verifies the receipt and current public bytes against the latest snapshot.
2. Writes and syncs the new stage.
3. Moves the old public leaf to a unique preserved name with `RENAME_NOREPLACE`, then verifies the moved inode and contents. A foreign object is restored only into a vacant public name; otherwise it stays preserved for inspection.
4. Writes and syncs an independent new snapshot.
5. Publishes the stage with `RENAME_NOREPLACE`, syncs the directory, and checks parent binding and published bytes before reporting success.

All namespace operations use retained directory descriptors through Linux `/proc/self/fd`; rebinding a public parent cannot redirect them into a replacement directory. Unsupported platforms refuse journal writes.

There is deliberately a publication gap between preserving the old leaf and publishing the new one. Readers may see a missing public leaf during this gap. Discovery inspects retained snapshots and reports interrupted/conflicting publication. Explicit recovery can republish a missing leaf using the latest receipt. A foreign leaf blocks further mutation until the conflict is resolved. Recovery does not automatically rename ROMs. Interrupted legacy migration retains the exact original JSON and can resume from it even if the public leaf was already moved aside.

Dismissal preserves evidence and writes a tombstone so the record is not rediscovered and the ID cannot be reused. No automatic snapshot compaction is included. Retaining full revisions increases disk usage with batch size and checkpoint count; future compaction needs its own preservation proof. Filesystem sync errors are failures, and retained evidence remains available. This does not certify every filesystem/device's power-loss guarantees or protection against a same-user process deliberately destroying the private snapshot store.

## Validation and review

The original two-process reproduction is adapted into `tests/r2_journal_ownership.rs`, with assertions for distinct IDs, matching Applied journals, and independent Undo of both operations. It failed on the clean base with one orphaned ROM. The original paused-writer interposer is retained and extended to the new `renameat2` boundary; tests also kill the writer in that gap and recover the prior operation. Forced same-ID process pairs prove exclusivity independently of random-ID probability. Additional tests cover stale receipts, symlink substitution, partial pending files, interrupted legacy migration, dismissal, fork-inherited locks and live History inspection.

Evidence and command logs: `/home/davedap/emuwiz-audit-ledger/2026-10-13-r2-journal-repair/`.

The full core and GUI suites also exercise the shared MAME publication adapter, conversion queue recovery, Organisation, platform plan Undo, and existing atomic parent-binding refusals. The GUI and other caller edits carry the mutable receipt through the existing workflows; Organisation candidate changes are not included. Final validation results and the exact local correction SHA will be recorded in that ledger. This change requires one independent safety review of the completed commit. No push or promotion is authorized.
