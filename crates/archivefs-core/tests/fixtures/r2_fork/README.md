# Targeted R2 fork regression

These C gates and standalone Rust driver are preserved from the independent
review of ac0c9d2d. Run only with private HOME/XDG/application/TMP roots, on
synthetic fixtures. `check.py` preserves every fixture and logs its path.

Build core through `scripts/cargo-iso --low-debug build -p archivefs-core --lib
--offline`. Find the matching target's `libarchivefs_core-*.rlib` from that build.
Compile `driver.rs` with `rustc --edition=2024 --extern archivefs_core=RLIB
-L dependency=TARGET/debug/deps -C link-arg=-Wl,--export-dynamic -o DRIVER`.
Compile each gate with `cc -shared -fPIC GATE.c -ldl -o GATE.so`.
Pass absolute DRIVER and GATE.so paths to `python3 check.py DRIVER GATE.so MODE`:

- `fork_fresh_gate.c`, `fresh`: child requests public Undo while parent pauses
  before its rename. Child and independent Undo must refuse; parent completes;
  subsequent Undo verifies restored bytes and matching final journal.
- `fork_gate.c`, `continue`: fork happens *inside* the intercepted rename. The
  child completes that already-entered syscall, but its inherited checkpoint
  must refuse. Its Rust destructor must not unlock the parent's flock. Parent
  must preserve Applying evidence for the ambiguous syscall result; independent
  recovery must restore bytes without a false-success Undo.
- `death_gate.c`, `death`: SIGKILL the parent while a non-exec descendant holds
  its descriptions. Undo must refuse until that descendant exits, then succeed.

No pre-syscall ownership check can prevent a deliberately interposed syscall
from forking after the check and issuing its own syscall. The continuation case
asserts safe checkpoint refusal and recoverable evidence, not prevention of that
external mutation. This is distinct from a child legitimately acquiring a fresh
operation lease after inherited handles are dropped.
