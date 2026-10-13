# Bounded legacy checkpoint recovery

The legacy R2 writer preserves every prior snapshot and displaced public leaf.
Its 128 MiB accounted-evidence and 256 KiB checkpoint limits still apply. New
transactions remain limited to 50 entries. None of those limits is raised.

Ordinary checkpoint publication now withholds an accounting allowance for a
complete recovery pass: two maximum-size checkpoint publications per outstanding
entry and six additional publications for reconciliation, legacy adoption,
transaction begin/end and failure handling. A publication is refused before its
staging file is created if its own charge plus that allowance cannot fit.
All arithmetic checking allowance size and addition is checked; retained-object
charges saturate conservatively. RolledBack/Skipped entries need no reverse move.

Before Undo reconciles evidence, changes transaction state or reverses a file,
it checks the current receipt against owned snapshots (or the exact legacy raw
bytes), charges every retained object, verifies checkpoint size, and checks the
entire pass allowance against both the accounting cap and observed free space.
The pass holds the existing process-bound operation lease. Its checkpoint count
is finite, consumed before each publication attempt, and discarded when that
pass exits. A different process/thread cannot spend this allowance; forked
processes still fail the existing PID binding. No budget check grants operation
or receipt authority, and normal per-checkpoint identity/exclusion checks remain.
The synthetic V2 adapter has its own preallocated container and bypasses this
legacy accounting only under the existing Linux cfg(test) gate.

This is **accounting headroom, not durable filesystem space reservation**.
Concurrent unrelated disk consumption or real ENOSPC/EIO can still interrupt a
pass. Earlier snapshots and in-flight facts survive; restart must recheck the
remaining allowance. No refusal implies FullyRolledBack. The system never
reclaims or overwrites recovery snapshots to manufacture capacity.

An already oversized/cap-exhausted old transaction now refuses before further
ROM mutation. It does not become newly undoable: in particular, existing
100-entry journals above 256 KiB and owned histories already using most of
128 MiB still need a separately accepted bounded legacy recovery/cutover route.
The 75-entry failure formerly began Undo and restored 64 files before stranding
11; the revised preflight refuses the same original history before restoring
any file. This is a safe-refusal correction, not a claim that all old journals
have a supported automatic Undo path. Repeated retries/I/O errors, growing
failure diagnostics or externally added evidence can also exhaust the old
snapshot format. V2 remains disabled and online migration remains prohibited.

## Production dependencies inherited by the accepted V2 candidate

- `ac0c9d2d`: production journal publication/read/discovery/dismissal, random
  transaction IDs, receipt revisions, per-transaction operation leases and
  snapshot preservation. Mutable checkpoint signatures affect Rename, MAME,
  conversion, organisation, Playing Library, repair and other shared consumers.
- `94b29174`: production PID-bound lease protection, ambiguous Apply handling,
  and the legacy capacity policy corrected here.
- `a8e7d85f`: public read-only V2 schema, materializer and budget calculations.
- `724b65ef`: V2 on-disk writer is Linux cfg(test) only.
- `0e04805d`: checkpoint dispatch to that adapter is Linux cfg(test) only.
- `1230ef7e`: synthetic checkpoint/recovery test coverage only.
- `0c922b34`: public read-only runtime projection; restart mutation adapter is
  Linux cfg(test) only.
- `4ab8eefb`: signed issuer/grant/consumption code is Linux cfg(test) only; ring
  is a dev dependency. It does not install production authentication.

Remaining activation gates include a genuinely separate trusted issuer and
protected consumption store, anti-rollback enforcement against recovery-client
credentials, enforced exclusion of old/noncooperating writers, durable file and
parent-directory ordering, and an offline-only legacy migration protocol.
Mode 0700 under the client's own UID and advisory locks are insufficient for
those properties. No production activation or migration is provided here.

## Regular-file ordering correction

For regular-file RenameMove, the executor now opens and verifies both parent
bindings, synchronizes the existing file, performs the same no-clobber rename,
and synchronizes both held parent descriptors before permitting the completion
checkpoint. A single parent is synchronized once when both paths share it.
Process and named-directory identity are checked around synchronization.
An ambiguous syscall result or failed synchronization retains Applying or
RollingBack intent; it cannot be treated as a completed or skipped move.
Reconciliation of an observed completed regular-file move also synchronizes the
file and parents before publishing its completion fact. Restoring a displaced
foreign object/opt-in symlink preserves the existing no-clobber behaviour and
synchronizes parents without opening a symlink target.

Actual fsync EIO injection covers both forward and reverse moves. The original
code never reached the injected ROM-parent fsync; the corrected code refuses
completion, retains in-flight facts and completes Undo after the fault is
removed. Permanent tests assert the intent is already journalled at the
parent-sync boundary and that both distinct parents are synchronized.

This is Linux filesystem synchronization ordering, not a hardware power-loss
certification or exclusion of hostile namespace changes. Copy/link/replacement
operation families still require their own complete durability examination.
Path-to-syscall identity races and old/noncooperating writers remain an
activation blocker requiring an enforced filesystem/credential boundary.

## Trust infrastructure still absent

The accepted issuer and consumption code remains unchanged and test-only. The
independent acceptance reproduced spent-marker rollback resurrecting a grant
when the trusted store's contents can be administratively reverted. Root-only
ownership/service isolation is not established by using mode 0700 under the
recovery client's UID. This correction does not call that arrangement production
authentication or anti-rollback protection.

A production issuer must authenticate an explicit decision independently of the
journal and client-supplied key/configuration. Its original-authority records,
private key and consumption store must be owned by a separately protected
service identity outside client/old-writer write control. The service must
consume durably before granting mutation, fence replay and enforce bounded
retention. Journal/ROM mutation must occur within an exclusive namespace where
old writers cannot reopen writable paths. Legacy cutover needs enforceable
offline quiescence and restart prevention, not a process scan or advisory lock.
No such deployed authentication/service/exclusion infrastructure exists in this
candidate. It cannot be replaced with another same-UID object or copied digest.
No service installation, permissions transfer or production mutation is enabled.
