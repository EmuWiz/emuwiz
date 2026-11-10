#!/usr/bin/env bash
# Runs the cargo-iso and cargo-retention tests. Fake cargo, private HOME and temp
# worktrees only; builds nothing and never touches ~/.cache/emuwiz-cargo-target(s).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
bash "$here/test-cargo-iso.sh"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_retention.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_retire.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_retire_fencing.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_window.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_retire_residue.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_incremental.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_maintain.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_maintain_remediation.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_maintain_r2.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_immediate.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_lifecycle.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_activation_safety.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_only_selection.py"
python3 -W error::ResourceWarning "$here/test_emuwiz_cargo_privileged.py"   # real root via sudo -n; skipped without it
