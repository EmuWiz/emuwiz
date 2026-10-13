# Stage 2A: isolated synthetic V2 storage

This implements storage, not production recovery. The module is compiled only under `cfg(all(test, target_os = "linux"))`. No production Apply, Undo, journal discovery, migration, file-operation authority or admission guard calls it. The Stage 1 public API remains read-only. Online legacy migration remains blocked; the accepted pre-R2 exclusion finding is not reopened here.

## Scope and ownership

A fixture root must already be a private, owner-only directory. All absolute path components are opened without following symlinks. Reservation exclusively creates `emuwiz-synthetic-recovery-v2/container.v2`; an existing namespace is refused, never cleaned or silently adopted. The file is created exclusively with mode 0600; the namespace has mode 0700. The container has one link. No writer code unlinks, renames or truncates evidence.

One directory flock covers the complete storage session. Independently opened sessions refuse while it is held. A session records the acquiring PID; inherited sessions refuse operations and their destructor does not unlock the parent's open description. If an inherited descriptor outlives a killed owner, exclusion can persist until that descriptor closes: fail-closed availability loss, never automatic lock breaking.

A trusted external Ticket captures root/directory/file device and inode identities and the expected base digest. Reopen checks these identities, mode, owner, link count, expected base binding, exact file length and allocated blocks. Path operations use held directory descriptors. A ticket is not reconstructed from a valid-looking on-disk V2 record. Tests retain tickets in the supervising fixture; JSON handoff files are test orchestration, not an authenticated production receipt mechanism. A production restart authority mechanism is outside this stage.

Private permissions exclude ordinary other-UID access. Locks exclude cooperating processes. Neither a directory name, a checksum nor flock protects against a privileged or deliberately noncooperating same-UID process directly altering arbitrary files. Observed symlink, identity, content, allocation or chain conflicts refuse; this is not a claim to eliminate every hostile same-UID check/use race. Production confinement requires its own approved threat model and authority checks.

## Format and durable ordering

The experimental container is distinct from Stage 1's 111-byte logical frame format. Its immutable header contains magic `EWSYNV2\0`, exact base length, slot count, digest and total container length. The complete original base bytes follow, preserving unknown metadata. Each byte is encoded as two nonzero nibble bytes (values 1..16), so an interrupted sequential prefix can be distinguished from unwritten zero capacity. The base has a one-byte A5 commit marker; its region is rounded up to a filesystem block boundary.

Each semantic fact owns one separate 4096-byte slot: 222 encoded frame bytes, one commit marker, then zero padding. Entry slots correspond to the seven fact tags; directory slots cover intent/completion; global slots cover cancellation/seal. Apply cannot write the fixed Undo slots. Repeated facts do not allocate another slot. Digest predecessors reconstruct order independently of physical slot order; missing predecessors, branches, invalid transitions, wrong slot identities and malformed checksums refuse. A pending slot prevents a completion observation.

The first packed prototype was revised before completion: sharing a filesystem block between distinct immutable records would expose earlier evidence to a later torn block write. The final layout isolates the base and each record on filesystem-block boundaries. This costs more than the Stage 1 logical sizing estimate, while remaining linear. It assumes the filesystem/device respects block confinement; arbitrary device corruption is detected where possible, not made recoverable by this format.

Initialization order:

1. Exclusively create namespace and container; acquire the directory lock.
2. Check ext4 with 4096-byte filesystem blocks. Refuse other filesystems in this experiment.
3. `posix_fallocate` the entire lifecycle container, initialize every reserved byte, and `fsync` the file. This converts unwritten extents before admission.
4. `fsync` the namespace directory, then the root directory. Verify size and actual allocated blocks before returning a Ticket/session.
5. Write the encoded base, `fsync` data, write its commit marker, then `fsync` again. Only now is base publication acknowledged.

Each record repeats: validate the complete proposed logical sequence and existing evidence, check identity/allocation, complete only the exact matching uncommitted prefix, `fsync` payload, write commit marker, `fsync` again. No committed payload is rewritten. Replaying a committed fact still synchronizes the file before acknowledging a retry. No mutable tail pointer or ever-growing snapshot history is needed.

Crash before successful reservation returns no admission ticket. The fixed orphan namespace is retained and another reserve attempt at that path refuses. It is not automatically deleted or adopted. After successful reservation, interrupted base publication can retry against the same external authority/ticket. Interrupted record publication can retry only the same validated prefix in its reserved slot. A conflicting prefix, malformed nonzero tail or conflicting commit marker is preserved and refused. Incomplete observations are not FullyRolledBack receipts. Missing whole trailing records cannot be distinguished from an earlier valid prefix without an external checkpoint anchor; observations never confer file-mutation authority.

## Allocation bounds

Let S be exact base bytes, N entries, D created directories:

- Slots K = 7N + 2D + 2, from the Stage 1 transition model.
- Base region = round_up_4096(2*(64+S)+1).
- Container length = base region + 4096*K.
- Admission planning charge = rounded container length + 64 KiB directory/metadata allowance.

All arithmetic is checked; caller cap is enforced before namespace creation. These are experimental fixture caps, not changes to production's existing guards. The entire container is physically allocated and initialized before base publication. `st_blocks*512` must cover its rounded length, and file plus namespace-directory allocated blocks must fit the charge. Tests measure actual blocks before and after complete Undo and repeated retries, rather than treating logical length as allocation.

This reserves file data, not a guarantee of successful writes under every filesystem/metadata/hardware failure. No claim is made that free-space checks constitute reservation, or that st_blocks measures all global ext4 journal/inode overhead. Real I/O failure may still refuse; the same slots remain available for retry when the cause is resolved. No later forward action spends an Undo slot or creates another history file.

## Synthetic validation and limits

Tests cover 1, 10, 50, 75, 100 and 1000 entries; 75/100 include 300 KB of opaque legacy metadata. They independently decode the original base bytes and compare them after writes/reopen. Long UTF-8 source names are evidence strings, not actual ROM files. Full recorded Undo is reconstructed, not executed on source/destination files.

The suite covers all 223 payload-prefix lengths (including zero/full payload), repeated zero-progress ENOSPC retries, exact retry after reopen, initialization failures, corruption, foreign bases/frames, missing predecessors, wrong slots, capacity/overflow refusal, allocation loss, symlink/parent/leaf/hardlink rebinding, concurrent processes and inherited ownership. Real subprocesses exit without destructors at fourteen initialization/base/record boundaries. These are process-death tests, not hardware power-loss tests. ENOSPC/partial-write failures are injected through the I/O seam and post-boundary hooks, not by filling the shared SSD or claiming to simulate every kernel fsync failure.

The fork test uses only async-signal-safe libc calls in the actual child. The inherited Rust API/destructor path is additionally tested with a mismatched acquiring PID and duplicated file descriptions; it is not described as a Rust allocator/destructor campaign after multithreaded fork.

The preserved pre-R2 publisher is run explicitly through the ignored-by-default external-evidence test with `EMUWIZ_V2_OLD_PUBLISHER`. It successfully rewrites its own synthetic `.json` receipt both in the fixture root and when deliberately pointed into the V2 namespace; the complete V2 container remains byte-identical and its reconstructed completion remains intact. This proves that publisher's target-name separation, not immunity to arbitrary same-UID writes. Original legacy fixture bytes are separately retained. The historical publisher and its prior evidence are not modified.

## Offline legacy prerequisite and next boundary

No migration entrypoint exists here. A future offline migration must enforce exclusion before quiescing and until activation/recovery ownership is established: prevent old executables/credentials from regaining mutation access, stop all previously authorized old processes and descendants (including cached transactions and open descriptors), and prove that shutdown under the chosen OS-enforced boundary. A process scan or user attestation alone is insufficient. A separate service credential, enforced filesystem access policy and controlled service/cgroup lifecycle are candidate components, not an implemented or already-proved solution. Mount-namespace renaming or an ignored JSON field alone is not sufficient.

Existing legacy bytes/snapshots must remain preserved without becoming a second writable authority. The enforcement policy, crash/restart persistence and old-binary tests require separate authorization. Stage 2A does not perform that shutdown, change permissions on real data, or enable migration.

Before production integration: approve restart authority and confinement, validate device/filesystem durability assumptions with an appropriate fault environment, define physical-operation fact mapping, implement the external old-writer exclusion contract if legacy recovery is included, and adapt discovery/readers under explicit authorization. Test-only storage code must not be enabled in production merely because these synthetic tests pass.

## Recorded Stage 2A results

Final focused run: 26 passed, zero failed/ignored (12 Stage 1 tests, 13 storage tests, one subprocess-driver test registration). Fourteen actual process exits, all 223 encoded record-prefix lengths, five partial-base cases, and injected boundary errors completed. The first run's 12 failures were fixture setup errors: the temporary-directory builder inherited mode 0775, and the writer correctly refused it. The fixture builder now explicitly requests 0700; the writer's ownership check was retained.

An independent Python parser verified all six retained scaling fixtures, checking base bytes/digests, slot positions, frame hashes, predecessor chains, exact record counts and recorded completion without calling the Rust decoder.

| Entries | Immutable base bytes | Allocated container bytes | Distinct committed records |
|---:|---:|---:|---:|
| 1 | 809 | 40,960 | 3 |
| 10 | 5,705 | 307,200 | 21 |
| 50 | 27,585 | 1,499,136 | 101 |
| 75 | 341,260 | 2,842,624 | 151 |
| 100 | 354,935 | 3,588,096 | 201 |
| 1,000 | 549,935 | 29,782,016 | 2,001 |

Each namespace directory and each pre-existing synthetic root additionally occupied 4,096 bytes. File allocation did not increase between initial reservation, complete recorded Undo and three repeated complete retries. The 75/100 fixtures deliberately include 300,000 bytes of opaque metadata; their larger intercept is not quadratic checkpoint growth. Final test execution took 42.31 seconds after focused compilation. These are local ext4 measurements, not guarantees for unsupported filesystems.
