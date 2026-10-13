# Isolated trusted ownership registration

This foundation is disabled in default production builds. The optional
`experimental-ownership-registry` feature exposes the isolated Linux module;
there are no application callers, CLI commands, migration dispatchers, or Apply,
Undo, exact-resume or V2 activation changes. Tests compile the same module.
It does not fix the existing legacy boundary by silently changing its policy.

## Trust and authority

The issuer boundary reuses the protected-service design: an administrator
independently approves an original operation context and provisions a root-owned,
private, single-link approval file. The service loads that descriptor from its
trusted configuration, never from a journal or client-selected filename. The
registry directory, registry file and independent store-binding configuration
must also be root-owned and private. Public entry points require effective UID 0.
An ordinary process cannot issue registration by serializing a journal.

`ApprovedMove::observe` captures filesystem facts; it is not approval.
`Approval::provision` belongs exclusively in the administrator provisioning
process. It must not become an unauthenticated RPC or a wrapper around journal
import. Deployment still needs an authenticated user-approval handoff and
independently configured service identity. There is no production daemon or
installer in this change. A root administrator is trusted; same-UID filesystem
permissions are not presented as protection from an administrator.

An approved regular-file move includes its source and destination, source
device/inode, bounded content hash, size and timestamps, and both parent
device/inode/name slots. Registration re-observes these facts using no-follow
descriptor walks and refuses changed facts, existing destinations, conflicts,
unsupported files and oversized contexts. Another transaction label or journal
directory cannot change the object-indexed ownership query. Hard links and
renames preserve that binding. Reserved source/destination slots also prevent a
different object taking over the same approved location. There is no unregister
or release operation; inode reuse conservatively over-refuses rather than
forgetting a protected object. File content copies with new identities are not
the original object. Journal copies referring to the original object do not
change its ownership.

The registry returns ownership observations, **never a mutation capability**.
No match means unregistered, not proven legacy ownership. A future mutator must
query the independently configured registry for every actual affected object
and slot, including Undo cleanup authority; it must not choose a registry based
on recovery input or treat an arbitrary lookup as a transferable permission.
The current implementation supports regular-file move registration only.

## Bounded durable store

One exclusive-created file is physically allocated with `posix_fallocate`:
4 KiB header plus 64 slots of 64 KiB = 4,198,400 logical bytes. Each administrator
approval permits at most 100 objects, each regular source at most 1 GiB, and a
serialized payload bounded below one slot. These are isolated registry limits,
not changes to legacy transaction capacity. Allocation failure leaves the
incomplete file for explicit investigation and never truncates an earlier store.

Initialization orders allocation, header write, file fsync, directory fsync.
The returned binding pins directory and file device/inode plus administrator
epoch; deployment must persist this in independent protected configuration before
enabling a client. A moved/replaced registry is not silently re-enrolled.

Every operation checks process identity and pinned filesystem identity, takes
an exclusive nonblocking flock on a fresh open-file description, and validates
the complete bounded registry. Records are append-only within preallocated
slots. Publication is payload/framing write, file fsync, separate commit-byte
write, file fsync, identity verification. Record framing binds epoch, slot and
payload using a hash. **The hash detects corruption; it is not authentication.**
The protected issuer/store supplies the trust boundary.

Identical retries reuse the durable record and fsync before reporting success.
Conflicting registrations are refused. An incomplete, corrupt, reordered or
conflicting slot blocks the entire store; no record is skipped, truncated,
replaced, or inferred committed. A crash before any record bytes can be retried;
a crash after the durable body but before the commit marker requires an explicit
future administrator repair procedure. No automatic repair is implemented.
Concurrent participants use the same inode lock. Forked handles cannot execute
or release a parent's lock. This lock does not exclude legacy ROM writers.

These guarantees depend on the filesystem honoring allocation and fsync. Tests
exercise process death and injected ENOSPC, not physical power failure. A trusted
administrator restoring older bytes to the same inode is outside the store's
anti-rollback guarantee. Deployment must define an external monotonic witness or
managed restore/epoch rotation policy. No client may replace pinned configuration.

## Historical enrollment and production blockers

Historical journals are never automatically enrolled. An eventual offline
enrollment needs authenticated administrator/user approval backed by an
independently retained original approved plan, exact operation and cleanup
authority, original protocol, original journal context, and verified current
filesystem identities/state. A journal, copied digest or filename alone cannot
supply those facts. Missing independent evidence must retain refusal, with the
original evidence preserved.

Before production integration, approve and implement service provisioning and
client authentication, protected binding persistence, restore/anti-rollback
policy, complete operation coverage, and an enforceable exclusion/cutover that
stops older writers and prevents their restart. Neither process scans nor this
advisory registry lock establishes that cutover. Registration must occur before
any R2 mutation; actual mutation requires fresh, confined state validation and
the existing approval/recovery protections under the approved service boundary.

Ordinary legacy Apply/Undo remains unchanged. The earlier three boundary probes
are not claimed green in live legacy APIs: closing those paths requires the
future explicitly approved wiring and historical enrollment contract. This
commit provides real bounded durable registration infrastructure and privileged
synthetic tests, not production recovery activation.

## Host authority: initial user namespace (post-review change)

Effective UID 0 and root-owned files are not sufficient. In a user namespace
created by an unprivileged host user (`unshare -Ur`), the process has effective
UID 0 and the user's own files appear root-owned, so the original UID/ownership
checks could be satisfied by a namespaced "root". `administrator()` now also
requires `/proc/self/uid_map` to be exactly the initial-namespace identity map
(`0 0 4294967295`); an unreadable or any other map is refused. Consequently a
rootless or user-namespace-remapped container cannot act as the issuer. If a
deployment ever needs a delegated namespace, that must be a separately reviewed,
explicitly configured identity, not a relaxation of this check. This change
postdates the independently reviewed commit `d6212eb6` and needs its own narrow
independent review. It does not make /proc untrusted-proof: a root administrator
and the host's initial namespace remain the trust anchor.

## Requirements before any production wiring

These are NOT addressed by this foundation and the three legacy ownership
bypasses remain open: production Apply, Undo, recovery and journal mutation are
not wired to this registry.

Must be resolved before wiring:

* **F1 - lookup cost.** Every operation re-reads and re-validates all records and
  the conflict check is quadratic. Measured: the 64th registration and each
  lookup at 64 x 100 objects take about 4 s while the exclusive lock is held.
  An indexed or incrementally validated form is required.
* **F3 - interrupted records.** A digest-valid body without its commit marker
  blocks the whole store, and there is no administrator repair or completion
  path. A designed, audited repair procedure is required.
* **F5 - combined admission API.** Object lookup and location lookup must become
  one admission query that returns a single refuse/own decision (error = refuse),
  so a caller cannot act on one lookup alone.

Also required:

* Authenticated approval handoff and independently protected binding
  configuration (service provisioning).
* Safe offline historical enrolment from retained original approvals; never from
  journals alone.
* Enforceable legacy-writer exclusion and prevention of restart; the registry
  flock is advisory.
* Anti-rollback / managed epoch policy or an external monotonic witness.
* Stable-inode filesystem and local-filesystem checks (FUSE, mergerfs, NFS) and
  handling of copy-on-write allocation.
