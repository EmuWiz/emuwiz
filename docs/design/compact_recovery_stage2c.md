# Stage 2C — bounded synthetic RenameMove recovery

This extends Stage 2B's Linux `cfg(test)` adapter. It does not activate V2 in
production, change admission limits, enable online migration or migrate journals.
The existing transaction executor, confined rollback, reconciliation policy and
process-bound operation lease are reused. The existing read-only `classify_entry`
function is visible internally to this adapter; its implementation is unchanged.

## Restart and interrupted records

Restart requires the original externally trusted base, object-bound Ticket and
committed prefix. The adapter validates the original operation family, confinement,
content identity, storage identities, process ownership, record binding and chain.
It compares full receipts before entering Apply/Undo. Restart does not mint a new
approval, infer replacement authority or recapture a changed file as the baseline.
Fresh Apply is allowed only for the original, still-planned approved transaction
with no recorded facts. A spent transaction cannot be reapplied.

A pending record is no longer an automatic dead end. Under both the V2 namespace
lease and existing process-bound operation lease, repair derives the only possible
semantic fact from its fixed slot. It constructs the expected frame using the
original base digest and committed predecessor, checks every retained prefix byte,
and validates the proposed transition. A different prefix, unsupported slot,
foreign base or lost trusted prefix refuses without rewriting retained evidence.
The same reserved slot is completed; prior committed blocks never change.

Before finishing ApplyComplete, the existing classifier must confirm the recorded
object at the destination and absence at source. UndoComplete requires the original
object restored at source and absence at destination. NoMutation after an Apply
intent requires the same source-side confirmation. A pending final seal rechecks
restored entries. The root remains identity-bound and its ancestor chain is checked
without following links. Intent/failure facts do not assert a successful mutation;
existing reconciliation interprets their filesystem state next. Repair performs
journal I/O only, never a ROM mutation or an alternate rename implementation.

An ApplyFailure fact remains in-flight (`EntryState::Applying`) on reconstruction.
It records a failed attempt, not proof that the filesystem operation did not happen.
The previous projection used ApplyFailed, which the existing rollback loop skipped;
the completion seal then refused because evidence was still unresolved. A focused
red test reproduced that stranded recovery. Keeping the in-flight state makes the
existing reconciler establish Applied or Skipped before Undo. A recorded error
remains visible; no new baseline or operation permission is inferred. Both the
moved and unmoved cases are tested. UndoFailure retains the core's explicit manual
review semantics and never becomes permission to retry a changed output blindly.

Short writes or ENOSPC during repair retain exactly matching evidence and can retry
without another slot or snapshot. Committed facts are immutable and idempotent.
A conflicting prefix or changed filesystem identity remains an explicit refusal,
not permission to discard the pending record. This is an availability limitation
requiring inspection, not a false completion receipt.

The trust source is still a synthetic supervisor. Private test handoff files are
not production authentication. The tests prove no authority expansion relative to
that trusted original approval. They do not prove protection when a privileged or
hostile same-UID writer replaces both the supposed approval and its trust source.
A prefix only anchors evidence the supervisor already observed. Production must
provide durable trusted approval/head continuity, including crash windows before
an external observer sees a newly committed tail.

## Operation inventory

| Existing variant | V2 adapter status | Why / missing work |
|---|---|---|
| RenameMove, regular files, same private directory | Supported and tested | Existing preflight, no-clobber executor, identity reconciliation and confined rollback |
| RenameMove of symlinks/other objects or across directories | Explicitly refused | Expand confinement/identity tests and directory lifecycle mapping first |
| ReplaceExisting | Explicitly refused; further implementation | Exchange and preserved-original identity must both survive restart; cannot substitute ordinary rename facts |
| CreateSymlink | Explicitly refused; further implementation | Source deliberately remains; link target and owned destination proof differ from RenameMove |
| CreateHardlink | Explicitly refused; further implementation | Both names exist, shared inode/link-count ownership and Undo authority need explicit mapping |
| CreateCopy | Explicitly refused; further implementation | Source remains, new destination identity differs, temporary publication evidence needs mapping |

All four non-RenameMove variants have refusal tests before namespace creation.
Directory cleanup and mutable exact-resume envelopes remain refused too. No extra
operation family was enabled merely because an existing mutation helper exists.
The approval/restart evidence mapping is equally necessary.

## Concrete offline cutover contract (not implemented or authorized here)

Threat model: the host administrator and maintenance boot image are trusted;
old ordinary user applications, scheduled jobs and emulator processes are not.
If old writers retain administrator/kernel authority, this design cannot fence
them. Do not claim exclusivity under that stronger threat model.

1. Provision and verify a trusted maintenance boot environment which does not start
   the installed OS services, user sessions, schedulers or old EmuWiz binaries.
   Perform a full shutdown/reboot into it. This terminates old processes and their
   inherited file descriptors; a process scan is not the proof. Keep target
   filesystems unmounted or read-only until maintenance ownership is established.
2. In that environment, inventory the exact source/destination/journal filesystems,
   mount aliases, directory identities, file identities, owners, groups and ACLs.
   Preserve original journals/snapshots byte-for-byte with checksummed manifests.
   Refuse unknown aliases, unaccounted writable access, network writers or unsupported
   shared storage. A local reboot cannot quiesce another machine.
3. Create a dedicated recovery-service UID and private journal/collection roots.
   Enforce exclusive write/search access using ownership and permissions/ACLs on
   every relevant ancestor and object. The old desktop UID and its groups must have
   no mutation access through any alias. Keep original identities/paths stable;
   do not assume copying a ROM preserves the recorded inode identity. Revalidate
   content and identities against original approved receipts before migration.
4. Configure the installed system, while still offline, so only a root-controlled
   fixed service executable can run with that new UID. Unprivileged users cannot
   start arbitrary binaries as it, modify its executable/unit/approval store, or
   acquire capabilities that bypass its DAC/ACL boundary. The GUI becomes a client
   of that service rather than a process with direct collection-write credentials.
   Old binaries may restart under the old UID but kernel permission checks deny
   mutation. Root administrators remain trusted and can deliberately override this.
5. Only after this enforced boundary exists may an approved migrator create V2
   authority from verified legacy receipts. Preserve originals read-only. Maintain
   a root-controlled cutover manifest with old/new identities and digests and an
   explicit not-active/active state. Publish authority durably before activation;
   synchronize records and directories before a durable activation decision. Never
   leave independently writable legacy and V2 authorities for one transaction.
6. Every service start validates that manifest and the actual credential, mount,
   ownership/ACL and evidence bindings. Missing, partial, conflicting or unsupported
   migration state keeps the service disabled and files protected. A crash before
   activation returns to maintenance recovery, not the old writer. A crash after
   activation resumes only the fenced V2 service. Disable-to-recover does not restore
   desktop write permissions or automatically start legacy binaries.
7. Acceptance must boot/reboot the deployment, start preserved old writers and their
   scheduled restart paths under old credentials, and demonstrate denied writes to
   collections AND journals, including aliases. Kill migration at every publication
   boundary and prove exclusive, retryable recovery from retained originals. Prove
   that no service grants its privileged UID to an old executable or untrusted client.

This is a concrete proposed enforcement model, not a tested deployment. EmuWiz
currently runs with desktop-user access; this task is not authorized to change
production ownership, boot policy or service deployment. The dedicated service,
boot-time fencing verification, migration manifest/writer and adversarial deployment
checks are absent. Therefore **production legacy cutover remains blocked**. Do not
replace these requirements with a scan, user attestation, lockfile or directory name.
Online migration remains prohibited.

## Remaining limits

- Production approval/head authentication and the offline deployment above.
- Lossless runtime metadata/global-state mapping: fixed frames preserve original
  authority, not arbitrary per-attempt timestamps and diagnostic strings. State-only
  checkpoints may coalesce. Nonterminal states still require recovery and never
  imply FullyRolledBack; detailed operation errors remain in the immediate result.
- Other operation families, exact-resume envelopes and directory lifecycle support.
- Process-crash testing is not device power-loss validation. ENOSPC is injected;
  the shared SSD is not filled. Local ext4 allocation support does not generalize
  to every filesystem or guarantee success during hardware failure.
- Cooperative process leases and private permissions do not defeat malicious raw
  same-UID/root writes; observed identity/chain conflicts fail closed.

No production activation follows from synthetic test success.

## Recorded validation

Two red regressions were captured before their corrections: restart of a pending
ApplyIntent refused, and a recorded ApplyFailure stranded Undo at a transition
error. Final focused validation: **44 compact tests passed** and **152 existing
rename/recovery tests passed**, zero failures or ignored tests. Earlier 41- and
43-test runs also passed before the final failure-record campaign was added.
Formatting and file-scope checks passed; the focused build compiled core and its
test binary. No broad workspace or GUI test/review campaign was run.

The Stage 2C campaign contains 18 before/after checkpoint process exits, 36
record-publication process exits and 45 injected short-write/ENOSPC cases, covering
all nine supported fact types (seven per-entry facts, cancellation and rollback
seal). Payload cuts are 0, 1, 75, 221 and 222 encoded bytes. It also includes ten
consecutive zero-progress repair failures and both moved/unmoved ApplyFailure
reconciliation cases. The predecessor Stage 2A/2B fork, storage, slot partition,
namespace separation and process-death regressions remain passing.

The failed-Apply conflict fixtures preserve their foreign file under a separate
fixture name before an explicitly requested recovery; the adapter never deletes
that file. The nine bad-Undo fixtures keep modified bytes in place and remain
incomplete through three restart attempts. Independent read-only Python checks
validated the record chains, source identities, restored bytes and final receipts
for 93 successful fixtures, and filesystem/receipt outcomes for nine refusals.
The simulated mismatched-PID repair test proves refusal before even creating an
operation-lease leaf; actual raw-fork coverage remains in the existing tests.

One-entry boundary fixtures allocate 40,960 container bytes. The full Apply/Undo
scaling rerun measured 40,960 / 311,296 / 1,519,616 / 3,031,040 allocated bytes for
1 / 10 / 50 / 100 entries. The 1,000-entry storage-only rerun measured **29,786,112
allocated bytes** for a **29,782,016-byte logical container**; the extra 4 KiB is
included in filesystem allocation accounting and fits the existing metadata
allowance. No assumption that logical length equals allocation was used.
Allocation stayed unchanged from reservation through recovery/retries. Prior
committed blocks and the immutable base stayed byte-identical. Full-record scans
remain a CPU/I/O cost; the storage bound is linear, not an execution-time claim.

Evidence: `/home/davedap/emuwiz-audit-ledger/2026-10-13-r2-stage2c/`.
