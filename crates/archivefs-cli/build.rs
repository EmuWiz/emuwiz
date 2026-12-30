//! Records which build this is, so `--version` can show it.
//! The rules are in `build/identity.rs`, shared with the GUI.
#[path = "../../build/identity.rs"]
mod identity;

fn main() {
    identity::record();
}
