# Isolated durable restart approval correction

Starting point: 0c922b34fa923710d5c66a213472358d19f39d62. This document
supersedes the approval semantics in compact_recovery_restart_reporting.md.
Everything mutation-capable in this correction remains Linux `cfg(test)`.
There is no production V2 activation, authenticated production approval service,
legacy migration, online cutover, or real ROM recovery.

## Trust boundary and issuer

The repository's existing exact-resume envelope and approved-path set record
reviewed choices, but are not an authenticated issuer. No suitable production
issuer was found. Do not turn their serialized contents into credentials.

The synthetic interface uses a distinct Ed25519 fixture issuer (ring, already
present in the dependency lock, added only as a dev dependency). The controller
registers the original synthetic plan independently of recovered journal data.
It retains its signing key in a separate owner-only test directory. Recovery
receives a public verifier and signed context/grant, never needs the private key,
and never issues its own grant. The expected verifier is configured separately
and pinned on the adapter. A token's own public key cannot select its issuer.
The old journal-derived confirm_restart entry point now always refuses.

The fixture controller is deliberately privileged: it represents a new user
review when a crash/retry fixture calls confirm_fixture. Those explicit fixture
decisions are NOT an automatic production reapproval mechanism. Some historical
subprocess drivers run the fixture controller as well as the recovery role;
the independent consumer subprocess probes receive only public inputs and do
not receive the controller configuration. This is not OS isolation between
mutually hostile processes under one UID. The cryptographic signatures are real;
the production identity, key provisioning and access-control service do not exist.

Production needs independently authenticated caller selection, a pinned issuer
key/configuration, protected signing authority and consumption storage inaccessible
to the recovery client and old writers. Same-UID mode bits do not establish that
boundary. Administrative deletion/restoration of tombstones or rollback of the
entire trusted approval store is outside this synthetic threat model. A protected
service/anti-rollback operational contract is required before production use.

## Persistent single use

Each explicit fixture decision publishes one signed bounded grant, using an
unpredictable 256-bit identifier and exclusive creation. It binds action, original
transaction authority, exact journal image, journal/root device and inode values,
and the current source/destination identity observations (including SHA256
freshness or absence). Transaction paths and immutable metadata are covered by
the original authority binding. Digests bind data; signatures authenticate the
configured issuer. An unkeyed digest is never called authentication.

The bounded signed record is stored separately from the recovery journal.
Publication writes the file, fsyncs it and fsyncs its pinned directory. Consumption
verifies the grant then exclusively creates used-<id>, writes the grant digest,
fsyncs the marker and fsyncs the directory. The exclusive create is the concurrent
consumption arbitration point; fsync completion is required before authority is
handed out. Every existing marker, including an empty or partial one, means spent.
No consumption marker or grant is deleted, reused or silently replaced.

Action, state/evidence and filesystem checks occur after consumption. Failure
then burns the grant. A process death after successful consumption cannot revive
it. The remaining process-local execution handoff is single-use too and is removed
at the start of every execution attempt, including failed calls. It is not itself
an authenticated approval and cannot be reconstructed after restart. A new signed
grant is required after failure or process death.

If storage cannot be opened, verified or durably written, no mutation authority
is issued. An error before durable consumption does not prove a tombstone reached
disk. We do not claim that an unavailable store can durably record a denied
request, nor claim power-loss persistence after a failed fsync. It remains safe
because repair/mutation is withheld. Once consumption succeeded, restoring journal
availability never makes that grant reusable. A real issuer must own policy for
new approvals, quota and recovery of the trusted store; this patch does not invent
another database or an automatic retry/reapproval service.

The per-grant serialized limit is 16 KiB. Oversized roots/contexts fail before
recovery. Each explicit NEW user decision uses new bounded approval storage; retries
of the SAME grant cannot create another marker. The journal's existing preallocated
budget remains unchanged. Approval-store retention/quota is a separate production
service requirement, not permission to delete recovery evidence.

## Trusted journal boundary

The raw-prefix reopen entry point refuses empty AND nonempty caller prefixes.
Reopen requires a separately configured verifier plus a signed nonempty boundary.
It binds the full container image and the independently registered Ticket: canonical
root, root/namespace/file identities and immutable base digest. Directory traversal
rejects symlinks/escape; the inherited Store checks pin ownership, file kind, link
count, permissions and process. Container hashing reads the held file descriptor,
not a leaf pathname that could follow a substituted symlink.

The context is checked around scanning. A fresh transaction with no operation
frames still has a nonempty signed boundary covering the immutable container;
an empty caller byte-prefix is never accepted as evidence. Reopen is read-only.
Pending checkpoint repair is deferred until AFTER durable grant consumption,
under the original operation lease. A changed journal invalidates the grant even
when the changed records parse correctly. Issuing a new boundary is a distinct,
privileged fixture-controller decision, not a decoder discovering trust from bytes.

## Ordering and races

1. Verify configured issuer and grant signature; atomically persist consumption.
2. Acquire/check process-bound operation ownership, validate the signed exact
   container image and relevant filesystem observations again.
3. Repair a pending record only under that consumed authority. Reconstruct and
   check the resulting receipt and observations; never automatically run Apply/Undo.
4. On explicit execution, remove the one-use handoff immediately, retain the core
   operation lease through validation and executor/rollback, and revalidate exact
   receipt and filesystem observations. Store ownership remains held throughout.

Concurrent cooperative recovery processes cannot both consume one grant or own
one Store. The existing confined executor/rollback policy is reused. No second
rename or rollback implementation is introduced.

This closes the tested consumption/validation ordering failures, NOT all hostile
filesystem races. Shared core operations still check pathname identities before a
later rename syscall; a writer with sufficient OS access can race that interval.
Advisory leases cannot exclude old/noncooperating writers. Production must remain
blocked until enforceable writer exclusion and the shared confined-operation
contract address this. No security claim is made against a malicious same-UID
writer or administrator altering the trusted control plane.

## Durability and legacy blockers

Marker/file/directory fsync ordering is exercised with fresh-process replay and
process death after consumption. Partial/corrupt consumption records fail closed.
The existing compact-journal partial-write/ENOSPC/process-crash campaigns remain.
Hardware power-loss behavior is not tested. The shared rename primitive still
lacks ROM-parent-directory fsync ordering relative to journal completion; this
correction does not fix or conceal that production blocker.

Online legacy migration remains prohibited. Offline cutover still requires a
controlled maintenance boot, exclusive storage access, protected service identity,
removal of old writer access through ACLs/mount aliases, prevention of restart with
write credentials, and a durable fail-closed cutover manifest. A process scan,
user attestation or advisory flock alone is insufficient. None of that production
infrastructure is implemented or enabled by these synthetic repairs.

## Validation of this correction

Final focused runs: 65 compact-recovery registrations passed (13 additions,
including a subprocess driver), and 152 existing non-compact rename tests passed.
Zero failures or ignored tests. The original empty-prefix probe was red on the
starting implementation. A self-signed-forgery probe was red on the intermediate
issuer implementation, then green after independently pinning the expected issuer.
The final negative probes include failed-execution handoff reuse, independent
process consumption, process death, stale evidence/identities, missing/corrupt
storage, symlink substitution and pending-record repair after consumption.

Independent-format read-only scripts checked 93 successful crash fixtures, nine
refusal fixtures, and three public consumption fixtures. The latter verified
Ed25519 signatures using Python cryptography, exact marker/grant SHA256 agreement,
pinned directory identity and the signed container image. This is a second decoder,
not an independent reviewer verdict. No signing keys were read by that verifier.

The three sampled grants each allocated 8,192 bytes, plus 4,096 bytes for a
32-byte consumption marker. A replay creates no second marker. New explicit
issuer decisions consume additional approval-store space, as distinguished above.
Journal allocation remained unchanged across repeated recovery: 40,960 bytes
for one entry, 311,296 for ten, 1,519,616 for fifty and 3,031,040 for one hundred;
the 1,000-entry storage fixture allocated 29,786,112 bytes plus its namespace.

Evidence: /home/davedap/emuwiz-audit-ledger/2026-10-13-r2-durable-restart/.
Original candidate and review evidence are preserved. This candidate is suitable
for independent re-acceptance of the isolated repairs, not production activation.
