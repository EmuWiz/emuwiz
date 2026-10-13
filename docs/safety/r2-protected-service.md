# R2 protected approval-service boundary

This is a synthetic-only hardening of the accepted compact recovery adapter.
The normal library still contains no V2 writer, mutation adapter, signing issuer
or service. Production activation and legacy migration remain disabled.

The test controller is an administrator. It retains the original approved plan,
issuer public key, private signing key and selected grant outside the journal.
The worker receives the original plan, independently pinned verifier and one
already-issued grant through a root-owned private registration file. It receives
no signing key. The IPC interface has no issuance or migration operation.

The endpoint's canonical parent must be root-owned and not group/other writable.
A preexisting socket is refused. The private registration parent must be
root-owned, canonical and mode 0700. Registration reads reuse the bounded,
no-follow, single-link approval record reader. The service requires effective
UID 0; this is an actual privilege boundary, not a same-UID permissions claim.

Linux SO_PEERCRED identifies the configured client. The client independently
checks that the endpoint peer is UID 0. Authentication of the client does not
issue recovery approval: the exact transaction ID, grant nonce, original plan,
pinned issuer, signed evidence and observed file identities must still match.
No caller-supplied path, issuer, journal digest or plan can become configuration.
Request and response frames are bounded at 16 KiB and reject unknown fields.

After validation the worker reuses Bridge::reopen_trusted, accept_approval_with
and Undo. The existing grant consumption writes and syncs its exclusive spent
record and parent before repair or ROM mutation. Existing process-bound store
and transaction leases, checkpoint validation and confined operations remain
in force. An incomplete rollback is never returned as a complete response.
Only matching materialized state and the existing final receipt produce success.
The comparison preserves the entire record except preflight observations,
per-attempt diagnostics and timestamps that the accepted compact format explicitly
omits. Transaction/entry states, operation authority, identities, unknown metadata
and directory cleanup authority remain mandatory exact matches.

The service performs one bounded request per process. Its controller must own
process launch and provide the endpoint/configuration; this experimental code is
not a production daemon, installer or authenticated GUI approval handoff.

## What this proves and does not prove

The privileged fixture uses a root-owned executable and configuration and an
actual unprivileged UID-65534 client, with a checked refusal of noninteractive sudo elevation, without adding system users, installing a service or
accessing production paths. It checks denied client writes/deletion/renames/reads
of issuer credentials and consumption evidence, retained consumption after a
worker death and restart, competing workers, restored synthetic bytes and final
journal state. The only new grant after a failed/crashed attempt comes from the
administrator fixture's explicit original-plan issuer.

The fixture administrator uses the host account’s authorised sudo access. A client with equivalent elevation would be an administrator, not within the unprivileged threat model. Root-owned storage prevents an unprivileged client from rolling back spent
records. It does not prevent a root administrator, restored disk image or backup
system from replacing the entire store. Stronger whole-store anti-rollback needs
an independently administered monotonic witness or a backup/restore protocol
that changes the trusted epoch and invalidates all outstanding approvals. No
hardware monotonicity or power-loss test is claimed here.

The regular RenameMove fsync correction provides tested Linux file/directory
ordering and ambiguous-result retention. The protocol remains conditional on
filesystem fsync semantics and storage hardware. Actual power loss, hostile
path-to-syscall races and non-RenameMove durability are separate activation gates.

## Offline legacy cutover remains blocked

A new private namespace excludes unprivileged pathname access; it cannot revoke
already-open writable descriptors, paused transactions or privileged old writers.
Production migration needs an approved external enforcement mechanism that
terminates all old writers under managed ownership, prevents restart, and denies
old credentials access to source/destination and journal namespaces across a
crash/restart. Process scans, user statements and advisory locks are insufficient.

An enforceable deployment could use a separately managed service identity and
exclusive mount namespace, revoke all old processes under a mandatory supervisor,
and transfer authority only after supervisor-controlled quiescence and durable
cutover records. No such deployment or migration is performed by this task.
The old 75/100-entry histories continue to have safe refusal, not a completed
Undo path. They must not be advertised as production-recoverable until bounded
migration and exclusion are independently accepted.
