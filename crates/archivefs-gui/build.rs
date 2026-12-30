//! Records which build this is, so About, Settings and the window title can show it.
//! The rules are in `build/identity.rs`, shared with the command-line program.
#[path = "../../build/identity.rs"]
mod identity;

fn main() {
    identity::record();
}
