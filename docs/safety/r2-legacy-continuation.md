# Bounded legacy Undo continuation (synthetic only)

This change does not enable V2, real migration, or an online cutover. All adapter,
continuation and issuer code remains behind `cfg(all(test, target_os = "linux"))`.
Normal legacy Undo continues to use the existing full-snapshot safety policy.

## Why the two fixtures refuse

The preserved pre-capacity publisher creates fully Applied 75- and 100-entry
regular-file RenameMove transactions. Their independent snapshots, displaced
publications and current public receipt remain necessary retained evidence.
The 75-entry fixture cannot reserve another full-snapshot Undo pass within the
128 MiB accounting bound. The 100-entry current receipt also exceeds the
256 KiB full-snapshot checkpoint bound. Splitting that transaction, dropping
snapshots, or raising those limits would not be a safe correction.

## Limited supported continuation

The existing fixed-slot V2 container can represent the same Undo lifecycle
without another quadratic series of full snapshots. The synthetic offline
controller must independently approve the complete Applied receipt, control the
whole fixture lifetime and exclude old writers. `prepare` checks exact agreement
with legacy discovery, direct-child confinement, regular-file operations, source
absence and destination inode/content freshness. Unknown metadata and the exact
original JSON remain immutable. Missing freshness, partially applied receipts,
other operation families, directory cleanup and resolved transactions are refused.

All legacy files remain at their original names and are hashed with identities.
Symlinks, hardlinks, unexpected nesting, evidence changes and capacity overflow
are refused. Accounting charges every retained file at the greater of rounded
logical size and actual blocks, plus the existing metadata allowance. It adds
V2's fully preallocated lifecycle and a controller-record allowance, then calls
the **existing** 128 MiB/free-space policy. The old 50-entry admission and 256 KiB
checkpoint limits are not changed or bypassed by the old writer. A V2 immutable
base uses the already accepted V2 format's own bounded allocation rules.

The existing materializer already starts from the exact Applied legacy base;
no invented ApplyIntent/ApplyComplete records or normalized Planned copy are
needed. An incomplete base cannot be decoded or grant Apply/Undo.
Exact interrupted base publication can resume in the same reserved container. Once complete,
Undo uses the existing confined rollback, reconciliation, process-bound leases,
signed grants and durable one-use consumption. Import itself grants no mutation
permission. Apply remains refused. Crash during Undo requires a fresh explicit
issuer decision before existing reconciliation resumes.

## Boundaries and outstanding activation blockers

- Tests establish an offline fixture by creating a fresh private root, running a
  known synchronous synthetic producer and waiting for its exit. This is not
  evidence that an arbitrary real legacy root has no old writer or inherited FD.
  No public API accepts a boolean claim that real writers have been stopped.
- A real cutover still needs enforceable exclusion of old processes and prevention
  of restart, including already-open descriptors. Process scans, advisory locks
  and a directory rename do not prove this. Real migration remains blocked.
- The fixture issuer is a privileged synthetic controller. The accepted protected
  service is unchanged. Its production deployment, authenticated user decision,
  restore/rollback epoch and offline cutover requirements remain prerequisites.
- The controller allowance bounds the tested handoff and retries; it is not an
  unrestricted allowance for indefinitely issuing fresh approvals. A production
  service must admit approval/audit growth separately before each issuance.
- Existing evidence already over 128 MiB, insufficient allocation space, missing
  original identities, ambiguous states or conflicting receipts still refuse.
  Nothing deletes evidence to make a refusal disappear.
- Fixed journal preallocation does not reserve directory metadata, approval files
  or every filesystem requirement for rename/fsync. Real ENOSPC/I/O errors can
  still interrupt Undo. Existing evidence and unresolved state are retained;
  recovery needs the underlying failure resolved and renewed authority.
- Process-death and injected partial-write tests do not establish physical
  power-loss safety, filesystem/controller honesty or administrator rollback
  resistance. Existing durability limitations remain explicit.
- If a crash occurs before the controller durably registers the new container's
  identity ticket, the partial container is retained and refuses automatic
  adoption. Original legacy evidence and ROM bytes remain unchanged. The direct
  base-write retry test has an independently retained ticket; it does not prove
  ticketless adoption or solve this initial-controller-publication boundary.

## Cases that deliberately remain blocked

The original 75-entry *already stranded* case is distinct from a fully Applied
75-entry receipt. Reproducing the old 94b29174 failure restored 64 files and left
11 destinations. It retained 134,012,928 accounted bytes. The existing compact
format alone requires 2,617,344 additional allocated bytes, before its directory
and controller allowances; only 204,800 bytes remain under 128 MiB. This cannot
fit without changing the accepted representation, removing evidence or changing
the cap. This patch does none of those. Mixed legacy rollback states are also
outside this narrowly supported import. All 75 byte strings remain preserved.

A 100-entry fixture with longer private paths retained 131,399,680 accounted
bytes; the complete proposed handoff required 136,477,328, above 134,217,728.
It correctly remained refused with all 100 original destinations unchanged.
The positive historical tests use a shorter private fixture path comparable to
the original reproduction; they do not establish that every 100-entry journal
fits. Admission depends on bytes and retained history, not entry count alone.

The frozen legacy public receipt remains historical Applied evidence after the
synthetic V2 Undo. Only the compact materializer reports the current outcome.
No production discovery/History handoff or durable retirement marker is enabled
here. Production cutover must make that ownership/state handoff unambiguous and
prevent any legacy writer from treating the frozen receipt as current authority.

Public-only pre-receipt JSON is not admitted by this adapter: legacy discovery
adds a derived receipt that is absent from the exact original base, so the full
receipt comparison refuses. That is an explicit compatibility limitation of
this slice, not proof that all such journals lack recoverable file identities.
The positive historical fixtures are owned R2-era legacy receipts, not every
historical serialization variant.

The large legacy fixtures use the existing independent synthetic issuer helper,
not the protected service's small registration IPC fixture. That service and its
16 KiB registration-record bound are unchanged. Its current registration embeds
the entire base and therefore cannot carry these large receipts. A reviewed
bounded protected registration/reference path is still needed before claiming
large-batch end-to-end service integration.
