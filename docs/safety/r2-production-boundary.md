# R2 production boundary: legacy operation compatibility

This slice is based on shipped R3 and the read-only compact evidence foundation.
It does not integrate the unmerged eleven-commit R2 stack.

## Two protocols, no implicit upgrade or downgrade

Production Apply, Undo, exact resume and reconciliation still use the existing
legacy single-checkpoint JSON publisher. Its owned temporary file is synced
before atomic replacement. R3's descriptor-bound moves, parent sync ordering,
in-flight states and containment refusals remain unchanged.

The donor branch `fix/r2-production-recovery-capacity` replaces that publisher
with a retained-full-snapshot writer. Its 50-entry admission, 256 KiB checkpoint
and 128 MiB retained budget are **requirements of that protocol**, not limits on
the current legacy writer. Importing those policies into legacy Undo strands
75/100-entry histories; removing the checks from the retained writer risks
partial Undo and unbounded retained storage. This slice does neither.

The production boundary explicitly refuses the donor's
`_emuwiz_journal_receipt`, `.r2-journal-ID`, `.r2-lease-ID`, `.r2-stage-ID-*`,
and compact-container evidence. It checks both the supplied transaction and
on-disk evidence before mutating entry points, before publication, and before
journal dismissal. An absent or stale public receipt cannot authorise overwriting
retained evidence. Malformed existing public evidence is preserved and refused.
Ordinary unrelated unknown JSON fields still round-trip.

This is a downgrade guard, **not a lease or hostile-writer exclusion mechanism**.
R2 activation must not run concurrently with a legacy writer. Removing or hiding
protocol evidence is not a supported conversion procedure. Arbitrary code with
filesystem mutation rights is outside this gate's authority model.

The compact foundation remains read-only. There is no compiled production V2
writer, recovery service, dispatcher, activation flag or migration path. Decoded
history and budget estimates do not grant authority. R2-marked histories need a
separately approved recovery path; the error says so rather than silently
choosing the legacy writer or deleting evidence.

## Compatibility validation

Synthetic 50-, 75- and 100-entry normal Apply/Undo batches exercise real files
and the existing production entry points. Legacy journals larger than 256 KiB
retain unknown metadata and complete Undo using one public checkpoint, without
retained snapshots. These tests do not imply unlimited batch admission for V2.

Thread-local test-build-only injection returns ENOSPC at the real atomic
publisher's pre-fsync stage. Before Undo starts, the old public journal and all
ROM locations remain unchanged. After the first reverse rename, failure leaves
the last durable RollingBack intent byte-identical; reloading that journal and
reconciling under R3 completes Undo. The injector's hit count is asserted.
This models exhausted storage; it is not a physical disk-full or power-loss test.
A free-space estimate would not guarantee future space, and this slice makes no
such claim or reservation. A genuine I/O failure can still interrupt legacy Undo.

## Next activation blocker

The retained-snapshot policy cannot be imposed on legacy histories, and the
compact continuation in the donor is synthetic-only. Before activation, provide
an independently accepted offline migration/recovery service that excludes old
writers, preserves original evidence, authenticates and durably consumes restart
approvals, verifies filesystem identities, and reserves a bounded recovery
allocation for the complete operation. It must support interrupted as well as
fully Applied legacy histories and all enabled operation families, or refuse
unsupported histories **before mutation** with an available recovery procedure.
Do not enable the donor stack or merely raise/bypass its limits to get past this
dependency. This slice delivers legacy compatibility and protocol separation;
it does not deliver production R2 ownership, migration or recovery guarantees.
