# R2 journal publication repair

Base: origin/main `4d1031f020e5769bc0a66dd82df6a16702756558`, freshly fetched on 2026-10-13.
Worktree: `/home/davedap/emuwiz-r2-journal-ownership-20261013`.
Branch: `fix/r2-journal-ownership-20261013`.
No matching active R2 worktree/branch or dirty implementation was found before creation. The Organisation candidate and review worktrees were not changed.

## Contract

A successful Apply has its own matching JSON journal and independent recovery snapshot. New IDs contain 128 bits of OS entropy, but atomic exclusive creation, not probability, owns the identity. Entropy failure aborts before a transaction can mutate ROMs.

`write_journal` now requires a mutable transaction. Its serialized ownership/revision receipt advances only after publication and directory synchronization. Callers must retain the returned handle or reload the journal; an older handle cannot checkpoint over a newer revision. Legacy JSON remains readable: a content digest binds the first migration to exactly the bytes read.

Per-transaction advisory leases cover the shared executor, rollback, reconciliation, exact resume, and outer directory-mutating adapters. Nested calls on the same thread and in the acquiring PID share the lease. A forked child cannot reuse a cached parent lease or checkpoint through an inherited operation. It must drop inherited handles and acquire its own independent lease; a live competing owner still blocks that acquisition. Other processes/threads fail closed. Persistent lease files are never unlinked by the protocol, and the lock releases when its last open description closes. SIGKILL of a parent does **not** release a description still held by a non-exec child; recovery refuses until that child exits or closes it. Recovery discovery takes the operation lease before inspecting a snapshot store, so GUI History polling cannot steal the checkpoint lock from a live Apply. Explicit unlock on normal release runs only in the acquiring PID: an inherited child destructor closes its descriptor without unlocking the parent's live lease or directory lock. Normal parent release still unlocks despite inherited descriptions.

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

Dismissal preserves evidence and writes a tombstone so the record is not rediscovered and the ID cannot be reused. No automatic snapshot compaction is included. Full revisions still have quadratic batch-size cost; the bounded policy below limits admission and subsequent growth. Future compaction needs its own preservation proof. Filesystem sync errors are failures, and retained evidence remains available. This does not certify every filesystem/device's power-loss guarantees or protection against a same-user process deliberately destroying the private snapshot store.

## Validation and review

The original two-process reproduction is adapted into `tests/r2_journal_ownership.rs`, with assertions for distinct IDs, matching Applied journals, and independent Undo of both operations. It failed on the clean base with one orphaned ROM. The original paused-writer interposer is retained and extended to the new `renameat2` boundary; tests also kill the writer in that gap and recover the prior operation. Forced same-ID process pairs prove exclusivity independently of random-ID probability. Additional tests cover stale receipts, symlink substitution, partial pending files, interrupted legacy migration, dismissal, fork-inherited locks and live History inspection.

Evidence and command logs: `/home/davedap/emuwiz-audit-ledger/2026-10-13-r2-journal-repair/`.

The full core and GUI suites also exercise the shared MAME publication adapter, conversion queue recovery, Organisation, platform plan Undo, and existing atomic parent-binding refusals. The GUI and other caller edits carry the mutable receipt through the existing workflows; Organisation candidate changes are not included. Final validation results and the exact local correction SHA will be recorded in that ledger. This change requires one independent safety review of the completed commit. No push or promotion is authorized.


## Targeted correction of independent review blockers

The ac0c9d2d candidate failed independent review. The correction remains on that
candidate's base; it is not a rebase or promotion. It addresses process-bound
lease reuse/destruction and bounded storage without replacing the publication
protocol. The original 240-pair author stress and the independent review's
passing crash/error, compatibility and GUI History evidence remain historical
evidence for ac0c9d2d, not newly executed totals for this correction.

### Fork boundary

The two reviewer reproducers are preserved in
`crates/archivefs-core/tests/fixtures/r2_fork/`. A fresh child Undo must refuse
while the parent is paused before its ROM rename; the parent then completes and
independent Undo restores the original bytes. In the continuation probe the
interposer deliberately forks *inside* the libc rename call and makes the child
complete that already-entered syscall. No prior PID check can prevent the
interposer from issuing that mutation. Core refuses the child's checkpoint,
and the child destructor does not release the parent's lock. If the original
rename now errors with its proven source missing, the parent preserves the
entry as Applying and reports an unsuccessful Apply, rather than recording
ApplyFailed on that entry and letting later Undo incorrectly skip it. Recovery
reconciles identities and restores the bytes. This is fail-closed recovery, not
a claim that arbitrary external syscall interposition can be prevented.

### Bounded storage policy

- New transactions admit at most **50 entries**. A persisted `bounded` receipt
  also enforces this when a new transaction later appends entries; removing that
  receipt flag makes the checkpoint stale/foreign. No automatic splitting occurs.
- Every serialized checkpoint is limited to **256 KiB**, including envelopes,
  paths, errors and ownership receipts. A long-path or metadata-heavy batch can
  refuse below 50 entries, or refuse a later enlarged checkpoint.
- At most **128 MiB of accounted retained evidence** per transaction. Accounted
  size includes numbered, displaced and partial files, the current public leaf,
  and transaction-labelled abandoned stages. Each file is charged the greater
  of allocated blocks and logical size rounded to 4 KiB, plus 8 KiB metadata
  allowance. Small lease/tombstone control files and filesystem directory
  overhead are not an exact filesystem quota. Old pre-correction stages remain
  untouched and consume actual free space; new stages include the transaction ID.
- Initial free-space admission uses `(4*N + 32) * 2 * (256 KiB + 8 KiB)` plus
  **32 MiB free margin**. Ordinary Apply and Undo together need `4*N + 5`
  checkpoints, with two complete files each. The extra 27 checkpoint allowance
  covers normal orchestration/reconciliation, not unlimited retries. For 50
  entries, admission requires **158,990,336 bytes** available (151.625 MiB).
- Before each publication (and before retaining raw legacy migration bytes),
  check the retained-size cap and free space for two rounded checkpoint copies
  plus the margin. Use `fstatvfs` on the retained journal directory descriptor.
  A failure preserves all evidence. No snapshot, partial file or old journal is
  automatically deleted, including on dismissal.

These are conservative admission checks, **not a space reservation**. Competing
processes, quotas, filesystem overhead or other writes can still exhaust space;
existing write/fsync errors still refuse success and retain prior complete
snapshots. Undo may need the user to free unrelated space. Repeated retries or
checkpoints can exhaust the per-transaction cap, including during recovery;
that requires separately reviewed recovery/export, never deleting evidence to
make this limit pass. Aggregate history is not capped or reclaimed: many
transactions accumulate until admission refuses on available space.

Old/legacy journals remain readable with unchanged receipt compatibility. They
are not retroactively subject to the 50-entry admission rule, but **all new
checkpoint writes**, including migration and Undo, must meet the snapshot and
retained-space caps. Oversized existing journals can therefore be read but
refuse automated recovery publication; preserve them for a separately reviewed
recovery procedure. This restriction is intentional and must be surfaced to the
user, not represented as a completed Undo.

A future approximately linear design could retain an immutable plan plus
checksummed append-only entry transitions and commit markers, with independently
proved torn-tail recovery and migration. It would need a separate protocol
review; this correction does not implement that rewrite.

Targeted results, measured sizes and exact corrected SHA:
`/home/davedap/emuwiz-audit-ledger/2026-10-13-r2-correction/REPORT.md`.
One targeted independent recheck of these corrected defects is required before
promotion, reusing earlier passing evidence where appropriate.
