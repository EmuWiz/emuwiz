# Stage 2B: synthetic transaction integration

This is a Linux unit-test-only integration. It does not activate a production
writer, change production admission limits, migrate journals, or make legacy
recovery safe for cutover. The sole hook outside `compact_recovery` is a
`cfg(all(test, target_os = "linux"))` checkpoint dispatch in `journal::write_journal`.
Without an explicitly installed thread-local fixture backend, even unit tests
continue to use the existing journal writer. Non-test builds contain no dispatch.

## Existing semantics, explicit authority

The bridge calls `executor::apply_transaction` and
`rollback::rollback_transaction_confined`, including the latter's existing
`reconcile_recovery` call. It implements no filesystem rename, rollback, identity
capture policy, or recovery reconciliation algorithm. Existing preflight,
no-clobber operations, identity checks and process-bound operation leases stay in
place. The storage session additionally retains its Stage 2A exclusive lease.

Admission supports only new, planned regular-file RenameMove operations in the
private fixture directory. Created-directory cleanup, other operation families,
legacy activation and mutable exact-resume envelopes are refused. This deliberately
bounded adapter is not a replacement for all existing transaction interfaces.

A synthetic supervisor supplies the immutable base, the Stage 2A Ticket and an
independently retained committed prefix. A valid-looking journal is insufficient.
Before entering either executor, the bridge compares the entire supplied receipt
with its current reconstruction and checks process, object identities and prefix
continuity. This also precedes rollback's terminal no-op branch. During every
checkpoint, all operation-bearing fields are compared with the immutable base:
paths, identities, operation variants, entry count, created directories, generation,
classifier, transaction identity and unknown metadata. Runtime state, preflight
observations, diagnostic text and timestamps are the only excluded fields.

The supervisor handoff JSON files in these tests are orchestration, not a proved
production authentication system. Prefix anchoring detects loss of already known
committed evidence. It does not magically detect removal of a tail that no trusted
supervisor ever observed. As in Stage 2A, cooperating-writer exclusion and private
permissions are not protection from a hostile same-UID raw writer. Production
restart trust and the accepted process/filesystem threat model still need approval.

## Checkpoint interpretation

The existing executor's Applying checkpoint publishes ApplyIntent before mutation;
its Applied checkpoint publishes ApplyComplete afterwards. Rollback's RollingBack
and RolledBack entry checkpoints similarly publish UndoIntent and UndoComplete.
The original immutable base is never replaced. Identical retries consume no new
slots. Every proposed transition is validated before publication.

On restart the observation is projected into the existing RenameTransaction type,
retaining complete original identities and operation authority. Existing recovery
code decides whether an interrupted rename actually occurred. If an UndoIntent
exists but reconciliation finds the reverse rename did not happen, the core can
retry its existing operation against the same durable intent. No new retry record
or alternate rollback policy is introduced.

A completed rollback seals only after every entry is undone or explicitly not
mutated. The core's untouched Planned entries become Skipped at this terminal
checkpoint; this records that they were never applied and permits the finite
protocol's stricter seal check. An unsupported transition returns a journal error
and retains previous evidence; it never fabricates a completion fact.

This is semantic reconstruction, not lossless legacy JSON checkpoint replay.
Per-attempt timestamps, detailed preflight strings and arbitrary runtime failure
text are not represented by Stage 1's fixed frames. Reconstructed failures carry
an explicit generic recorded-failure diagnostic. Original immutable metadata is
preserved. Global state-only checkpoints before an entry intent are coalesced:
a crash before the first ApplyIntent can reconstruct Planned; before the first
UndoIntent it can reconstruct Applied. They authorize no additional mutation.
An unresolved partial recovery is never reconstructed as RolledBack.

Exact entry identity/state and overall-state comparisons are exercised for
successful Apply, successful Undo and failed partial Undo. This does not establish
lossless parity for every transient global state, cancellation path, exact-resume
field or operation family. Those mappings are production activation blockers.

## Process death and evidence

The synthetic process driver exits without Rust destructors at six points: after
ApplyIntent, after the rename but before ApplyComplete, after ApplyComplete, and
the corresponding three Undo points. A different process reopens with the
supervisor ticket/prefix and invokes the existing confined rollback/reconciliation.
Assertions inspect source/destination bytes, captured identities, in-flight entry
states, final receipts and allocation. Tests retain the fixture directories.
These are process-death tests, not device power-loss tests.

The Stage 2A focused tests remain part of validation: all storage durability
boundaries, interrupted payload prefixes, injected ENOSPC, exact retries,
conflicting records, namespace separation using the preserved old publisher,
concurrent writers and fork ownership. No production disk is filled to simulate
ENOSPC. The bridge adds refusal before the transaction interface is entered for
stale/altered receipts, a mismatched acquiring PID and lost committed evidence.
The existing raw-fork test remains the actual fork evidence; the bridge PID test
is not presented as an allocator-safe Rust-after-fork campaign.

Legacy 75- and 100-entry records with large unknown metadata are decoded without
mutation, then explicitly refused for adapter activation. Their original bytes
and inode remain unchanged. Detection is not migration and provides no new legacy
Undo path. The older production capacity defect remains a reason not to activate
or promote this experimental chain as a production recovery fix.

## Why 1,000 entries occupy 29.8 MB

Stage 1 calculates logical frames of 111 bytes and estimates packed storage. Stage
2A instead isolates each of the `7N + 2D + 2` possible facts in its own 4096-byte
filesystem block, avoiding later writes in a block holding earlier committed
facts. Each payload byte also uses two nonzero nibble bytes to distinguish torn
prefixes from unused zero capacity. For immutable base size S:

`allocation = round4096(2*(64+S)+1) + 4096*(7N+2D+2)`.

For the preserved 1,000-entry fixture S=549,935, D=0: base region 1,101,824 plus
7,002 blocks (28,680,192) gives **29,782,016 bytes**. Stage 1 for the *same* base
would count 1,327,157 logical bytes and 1,946,671 accounted planning bytes. Earlier
Stage 1 examples assumed larger bases; comparing those without holding S constant
would conflate metadata size with storage layout.

This is linear in entries plus immutable metadata, with 8,192 bytes of global
fact slots, base/header rounding, and a 65,536-byte admission planning allowance
for metadata. Actual file blocks and namespace blocks are measured separately.
Repeated checkpoints/retries do not allocate new snapshot files. Full rescanning
on each checkpoint still has non-linear total CPU/I/O cost; bounded *storage* does
not imply constant-time validation.

## Remaining production activation blockers

- Authenticated restart authority and durable head continuity under the approved
  threat model; test supervisor handoff files are insufficient.
- Complete mapping for all consumers, cancellation, runtime metadata, exact resume,
  copy/link/replacement operations and directory cleanup; reader adaptations.
- Interrupted publication recovery UX and explicit retry authority beyond synthetic
  fixtures; unsupported transitions must remain fail closed.
- Filesystem/device durability validation beyond local ext4 process exits, and
  supported allocation/reservation behaviour on other filesystems.
- Enforceable offline legacy exclusion: prevent old writers restarting or regaining
  access, stop all prior authorized processes/descendants/open descriptors, and
  persist that exclusion across cutover/restart. A scan, directory rename or user
  attestation is not sufficient. Online migration remains prohibited.
- Legacy compatibility, including the stranded-Undo cases, must be validated only
  after an approved, enforceably exclusive migration/recovery design exists.

No production activation is authorized by passing these synthetic tests.

## Recorded results

Final focused validation: **33 compact tests passed**, including seven Stage 2B
registrations (one subprocess driver), plus **152 existing rename/recovery tests
passed** with compact tests excluded. Zero failures or ignored tests. The initial
32-test run also passed; the final run adds the explicit outside-fixture/corrupt
record check and repeated interruption assertions. One intermediate compilation
failed because of a missing closing brace; it was corrected before validation.
Formatting and scope checks passed. The test build also compiled the ordinary
non-test core library; no workspace-wide or GUI test campaign was run.

Six crash points plus three repeated interruptions at the same UndoIntent passed
with fresh-process recovery. Independent Python readers checked record bindings,
digests, chains, restored bytes and identities against final receipts for all four
end-to-end scaling fixtures and all six crash fixtures, without using Rust's
materializer.

| Entries | Base bytes | Container allocated bytes | Committed facts after Apply/Undo |
|---:|---:|---:|---:|
| 1 | 1,006 | 40,960 | 5 |
| 10 | 7,798 | 311,296 | 41 |
| 50 | 38,157 | 1,519,616 | 201 |
| 100 | 76,085 | 3,031,040 | 401 |

Allocation was identical before Apply and after complete Undo/repeated requests.
The storage-only 1,000-entry test was rerun and again allocated **29,782,016 bytes**;
it does not claim 1,000 filesystem renames were executed. Each measured namespace
occupies a further 4,096 bytes. Fixture files, supervisor handoff files and the
existing operation-lease file are outside the container measurement.

Evidence: `/home/davedap/emuwiz-audit-ledger/2026-10-13-r2-stage2b/`.
