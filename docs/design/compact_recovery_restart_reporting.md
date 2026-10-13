# Synthetic restart confirmation and runtime reporting

This increment builds on 1230ef7e. Production V2 Apply, Undo, migration and
journal storage remain disabled. `restart.rs` is reachable only through the
Linux test-only adapter. `runtime.rs` is a read-only public projection, with
no GUI wiring or mutation entry point.

## Confirmation contract

Reopening, decoding and projecting evidence never confirm an operation.
A reopened adapter requires explicit caller confirmation. The caller supplies
the selected transaction ID, independently retained authority digest, exact
approved source set, complete current receipt and requested action. The
existing executor approval set and `ExactResumeOperation` model are reused;
no new rename/rollback policy or serialized permission envelope is introduced.

The confirmation is private, non-serializable, process-local and single-use.
It binds the entire reconstructed transaction (including paths, original
identities and metadata), committed prefix, and current source/destination
identity or absence. File identity includes content freshness. Store checks
bind the namespace and root inode, exclusive ownership and process ID.
The core operation lease and confined executor remain in force. Each execution
rechecks the receipt and observed files before installing the adapter. A
failed or consumed confirmation requires renewed caller review. Apply cannot
resume a spent transaction; a fresh planned transaction still needs explicit
Apply confirmation after restart. Undo confirmation does not authorize Apply.

Current observations never replace approved original object identities.
Confirming inspection of a conflict can request the existing rollback engine
to return a truthful partial/refusal result, but cannot authorize it to mutate
the foreign object. This preserves partial recovery rather than treating a
changed output as a new approved baseline. New tests independently check that
changes *after* confirmation refuse before journal checkpointing or mutation.

Synthetic caller trust is explicit: the test supervisor stands in for the
user's selection and confirmation. Its fixture files are NOT a production
credential store. An adversary able to replace both supervisor selection and
journal is outside this experiment's authentication boundary. Production must
supply the selected ID/digest and approved paths from an authenticated review
context, never derive approval automatically from the journal being opened.
Approvals do not survive process restart. Existing trusted-prefix continuity
still requires a protected anchor; unobserved tail removal is not solved by
hashes. Existing pathname check/use limitations against hostile same-UID
writers remain; the proposed exclusive service ownership is not implemented.

## Read-only reporting

The projection distinguishes awaiting approval, applied, partially applied,
apply failed, Undo partially completed, fully rolled back, recovery blocked,
unknown/conflicting evidence, unsupported operation and legacy migration.
Undo availability is separate from transaction state: serialized evidence
requires filesystem inspection; inspected synthetic evidence can indicate
availability **after confirmation**, without issuing any permission token.
Next actions are review Apply, review Undo, inspect evidence, offline migration
or none. Missing/invalid evidence never produces a success state. A full
rollback requires the validated terminal seal; individual restored entries
alone are insufficient. Operation failures remain visible even though the
core reconciliation projection intentionally retains in-flight states.

The pure projection is evidence reporting, not a claim that files cannot have
changed since a recorded success. The adapter adds current filesystem checks
before reporting Undo availability or current completed-rollback state. Partial failure details remain generic;
the bounded protocol does not retain unlimited retry diagnostics or timestamps.
Legacy journals are detected read-only and never offered V2 execution.

## Durability and its limit

The preserved storage contract is:

1. Exclusive private namespace, checked full allocation, initialization,
   file sync, namespace directory sync, parent directory sync.
2. Immutable base payload write, file sync, commit marker write, file sync.
3. For each bounded record: payload write, file sync, commit marker write,
   file sync. Existing committed records are not overwritten.
4. Intent publication completes before the existing filesystem operation;
   its completion record follows the operation. Restart reconciles unresolved
   intents using the original object/content identity. Exact pending-prefix
   repair writes journal evidence only, never resumes a ROM operation.

The existing subprocess crash campaign covers checkpoint boundaries and
record write/sync/commit boundaries. Injected partial writes and ENOSPC are
preserved. Repeated retries use the same preallocated slots. These tests do
NOT emulate a power cut or a device lying about fsync.

A concrete production durability gap remains: `noclobber::rename_noreplace`
returns after renameat2 and does not fsync the affected ROM parent directory.
The compact container is in a different directory. A synced completion record
therefore does not prove the ROM directory entry survived power loss. This
increment does not change the shared operation primitive or claim power-loss
safety. Before activation, directory synchronization and interrupted-sync
reconciliation must be integrated into the shared confined operation contract
and validated on the supported filesystem. No hardware power-loss experiment
was performed.

## Legacy cutover and production decision gates

Online legacy migration remains prohibited. Advisory locks or process scans
cannot fence pre-R2 writers. The concrete prerequisite remains a controlled
maintenance boot with the old OS/services stopped, exclusive storage access,
and a dedicated service identity owning both ROM and journal namespaces and
their writable ancestors. Old desktop credentials must lose write access
through every alias/ACL/mount. Root-controlled executable/startup policy must
prevent restarting an old writer with the new service credentials. A durable
cutover manifest must bind old evidence, new authority and filesystem identity;
interrupted cutover stays disabled until maintenance reconciliation. Old
snapshots remain immutable evidence. Administrator/kernel compromise is
outside the boundary. Neither that deployment mechanism nor migration is
implemented or approved here.

Production activation remains blocked on authenticated caller selection and
protected head continuity, enforceable writer exclusion/offline cutover,
ROM-directory durability, deployment/filesystem qualification and integration
of this read-only projection into consumers. Non-regular-file RenameMove,
replacement/copy/link families, created-directory authority and exact-resume
envelopes remain explicitly unsupported by the synthetic adapter. This increment does not repair the existing production legacy storage-cap/Undo
limitation; V2 remains disabled.

## Focused validation on this increment

52 compact-recovery test registrations passed (including eight new checks),
with zero failures/ignored tests; the preserved 152 non-compact rename tests
also passed. The initial missing-confirmation regression failed on 1230ef7e
and passes after the gate. A separate read-only Python decoder checked 93
successful crash/recovery fixtures and nine truthful-refusal fixtures by
journal chain, receipt, filesystem bytes and identity. This was not a separate
review campaign. Formatting and scope checks passed; the core library and its
test target compiled. No full GUI/workspace test campaign was run.

Actual end-to-end container allocation (st_blocks * 512) was 40,960 bytes for
one entry, 311,296 for ten, 1,519,616 for fifty and 3,031,040 for one hundred.
The storage-only 1,000-entry container allocated 29,786,112 bytes plus 4,096
bytes for its namespace directory. Repeated retries did not grow allocation.
The layout still reserves a 4 KiB block per bounded fact slot and encodes base
bytes at twice their logical size; it is not the packed Stage 1 estimate.

Evidence: /home/davedap/emuwiz-audit-ledger/2026-10-13-r2-restart-authority/.
Synthetic fixtures and both the failed red run and intermediate build failure
are preserved there or referenced by the logs. The test helper now explicitly
confirms at the synthetic caller boundary; it is not production authentication.
