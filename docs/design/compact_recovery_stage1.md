# Compact recovery protocol: Stage 1 (read-only)

Base: 94b2917450765fa8dc45ba8adddb8c8298b30b23. This code does not fix production stranded Undo yet. No production reader or writer calls the new module. The existing 50-entry, 256 KiB and 128 MiB guards and process-bound leases are unchanged. This stage is not promotable as a completed R2 recovery repair.

## Schema and trust boundary

`dat::rename_apply::compact_recovery` owns the experimental version-2 schema. An immutable Authority contains the exact original UTF-8 JSON bytes and a private typed RenameTransaction. It preserves all operation variants, identities, replacement originals, roots, created directories, timestamps, receipts and unknown nested metadata, even fields the typed legacy model ignores. Duplicate JSON keys at any depth, malformed JSON and unknown typed operation/state variants are rejected. Resource limits are explicit inspection parameters, not retroactive admission policy.

SHA-256 of `EmuWiz/read-only-authority/v2\0` followed by the exact base bytes binds each frame. Transaction identity is inside those bytes. Whitespace changes deliberately change the binding; no lossy canonicalization of legacy evidence occurs. The deterministic frame is 111 bytes: magic EWR2 (4), version little-endian u16 (2), base binding (32), entry/directory index little-endian u64 (8), fact tag (1), previous distinct frame digest (32), SHA-256 of preceding 79 bytes (32). Global facts use u64::MAX. No variable record payload or implicit extension is permitted. Version/tag errors fail closed. Base bytes are transported separately in Stage 1; a future container manifest must bind their length and digest.

A checksum is integrity evidence, not authentication. Anyone can synthesize matching bytes. Neither Authority nor Observation provides a lease, a mutable RenameTransaction, or an API that calls rollback. `rollback_recorded` means only that the complete serialized facts claim completion. It is never a filesystem verification, Undo authorization, or FullyRolledBack receipt. Unknown legacy metadata remains opaque and cannot authorize effects; future migration must validate its consumers before use.

## Finite graph

Each entry follows Pending -> ApplyUnresolved -> Applied -> UndoUnresolved -> Undone. Pending or ApplyUnresolved may instead terminate Unchanged using NoMutation. ApplyFailure and UndoFailure are single monotone facts that leave the respective unresolved state unchanged. Reconciliation may record ApplyComplete only from ApplyUnresolved; NoMutation represents positive proof of no effect, not failure alone. The read-only decoder validates predecessor state, not the external filesystem proof; Stage 2 must supply that proof under ownership.

Retries replay the exact existing intent/failure frame and allocate no new semantic slot. An identical duplicate is ignored, even after later facts; changing its predecessor or payload conflicts. Distinct frames must follow the digest chain. Reordered or missing predecessors fail. Cancellation prevents new ApplyIntent, permits resolving an existing ambiguous intent, and requires each untouched entry's NoMutation fact. Cancellation alone is never rollback success. Each recorded created directory requires DirectoryIntent -> DirectoryComplete after all entries are Undone/Unchanged. RollbackSeal requires every entry and directory settled. No new distinct fact is accepted after sealing. A new Apply after Undo needs a new transaction.

Legacy Planned/PreflightPassed start Pending; Applying/ApplyFailed start ApplyUnresolved conservatively; Applied starts Applied; RollingBack/RollbackFailed start UndoUnresolved; RolledBack starts Undone; Skipped starts Unchanged. A legacy transaction-level success string does not synthesize a seal or directory cleanup.

## Interrupted writes and bounds

Every non-frame-aligned suffix rejects materialization with Truncated, including a suffix after a valid completion seal. Corruption rejects the whole result. Empty evidence returns only base observations, without a completion seal. Dropping whole frames can yield an earlier unresolved prefix, never invented completion. An arbitrary valid-looking complete base or sequence still cannot authorize mutation.

There are at most seven distinct fact slots per entry, two per directory and two global slots. Seven deliberately includes mutually exclusive entry branches. Retained record growth is bounded by this finite set, not API calls. The read-only input also has an explicit byte bound; duplicate wire frames cannot exhaust unbounded memory. A future writer must deduplicate before allocating or writing, rather than appending the accepted duplicate inputs used in decoder tests.

For base size S, entries N and directories D, maximum logical bytes are S + 111*(7N+2D+2). The checked planning estimate rounds the container to 4 KiB, adds S for base staging and 64 KiB for activation/metadata objects. Every addition/multiplication is checked. This is a format sizing model, NOT a universal filesystem allocation guarantee or durable reservation. Actual filesystem block/metadata needs and namespace layout must be proved before Stage 2 uses a budget for admission. It cannot claim a free-space query reserves bytes.

For S=1024+3072N and D=0:

| N | Logical bytes | Planning accounted bytes |
|---:|---:|---:|
| 1 | 5,095 | 77,824 |
| 10 | 39,736 | 138,240 |
| 50 | 193,696 | 416,768 |
| 100 | 386,146 | 762,880 |
| 1000 | 3,850,246 | 6,992,896 |

Growth is linear in base bytes, entries and directories. Large unknown metadata is stored once (plus temporary staging allowance), not repeated in every fact. Fixed overhead includes global facts, base metadata and activation allowance. These are calculated synthetic figures, not disk measurements.

## Legacy compatibility and migration contract

Stage 1 decodes synthetic 75/100-entry legacy bases larger than 256 KiB, retains their bytes exactly, and reconstructs complete recorded Undo sequences. It does not restore files and does not claim the original independently failing Undo fixtures now pass. Current production Undo remains unchanged and blocked in those cases.

Stage 2 must acquire the existing process-bound lease and directory handles; validate selected receipt, full authority and observed identities; preserve original public bytes and every old snapshot; calculate and durably reserve an incremental recovery-only plan. Old accumulated snapshots are preserved and are not charged against new-transaction admission limits. Legacy recovery is finite O(S+N+D), not an unlimited snapshot exemption. Larger valid bases require proportional storage and potentially segmented base transport; a decoder inspection limit must not become a permanent recovery prohibition.

Migration intent must bind original bytes, original owner/revision, target base, plan and reservation. Activation follows durable preservation and fencing, and mixed discovery exposes one logical transaction. Before activation, retain legacy authority; after activation, only the new owner may mutate. Crashes at every boundary must recover or refuse without losing originals. No legacy forward Apply is authorized by migration. Partial Undo requires object reconciliation, never inference from a status string.

Old-writer fencing remains unresolved: an extra ignored JSON property is insufficient. Prove exclusion against preserved old binaries, including inherited descriptors, or require explicit offline migration. Do not retain a writable stale JSON mirror. Preserve process/PID lease checks; serialized owner IDs alone never confer authority.

## Reader inventory at the base revision

Direct transaction JSON readers requiring adaptation:

- `dat/rename_apply/journal_store.rs` decode: primary selected receipt/snapshot parser and internal receipt metadata; must become version-aware without weakening ownership.
- `operation/attention.rs` rename discovery: directly deserializes RenameTransaction, must surface pending/refused migration rather than silently omit it.
- `dat/mame_merged_reconstruction/owned_attempt.rs` `transactions`/`read_json`: parses JSON values into transaction records under a directory handle and checks discovery conflicts; must understand activated/migrating records before permitting publication.
- `conversion_queue/durable.rs` owned output-directory validation: directly deserializes public transaction and recognizes exact R2 auxiliary names; must understand the new namespace conservatively.

Associated metadata readers: `recovery_state_migration.rs` decodes the exact-resume envelope; `repair/optical_conversion.rs` and CLI `repair/chd_recovery.rs` parse CHD recovery links and identities from unknown metadata. Preserve those fields and reconcile their effect authority before migration.

Associated adapters: `dat/rename_apply/exact_resume.rs` parses approval metadata from the transaction; preserve that metadata and distinguish recovery-only from Apply. `dat/rename_apply/history.rs` parses its separate History JSON, not the transaction payload; its callers still require version-aware discovery. GUI Organisation, MAME and Playing Library consumers using the journal interface must receive truthful projections, not fabricate writable legacy receipts. Test-only direct deserializations in `operation.rs`, `catalogue_supersession.rs`, journal-store and integrity tests need versioned fixtures. This source search is an inventory at this revision; repeat before integration onto a newer main.

## Exact Stage 2 proposal and gates

1. Finalize one preallocated container and activation manifest with finite offsets for the defined slots. Prove conservative filesystem charge and durable reservation for the entire lifecycle, including staging and Undo. Refuse unsupported reservation before mutation.
2. Specify restart of an interrupted slot: only complete an identical verified prefix under exclusive ownership; never overwrite conflicting bytes or allocate another retry slot. Prove sync ordering and preservation under ENOSPC, short writes and crashes at every boundary. No Stage 1 partial-prefix repair API is supplied.
3. Implement and independently prove old-writer fencing and single-owner mixed-version discovery before activation. Offline migration remains required unless online exclusion is demonstrated.
4. Add a recovery-only adapter to existing confined rollback, mapping every operation family's physical substeps, replacements and temporary-copy effects to sufficient intent/reconciliation facts. If the present abstract graph is insufficient for any physical substep, version the schema and recalculate its slots before enabling that family. Unknown metadata consumers require explicit validation.
5. Reuse exact 75/100-entry, near-cap, partial Undo and I/O failure fixtures in isolated copies; assert bytes, journals and receipts. Reuse passing fork evidence plus focused no-regression checks. Adapt the four direct readers and affected interfaces, not unrelated workflows.
6. New Apply remains disabled until the same reservation and full-lifecycle proof covers admission. The recovery-only slice must not be advertised as satisfying the whole production safety contract.

Unresolved gates: interrupted-slot completion proof, durable reservation, filesystem charge validation, physical-operation mapping, legacy segmentation, fencing old binaries and migration crash ordering. Stage 1 enables none of these and starts no new broad review campaign.
