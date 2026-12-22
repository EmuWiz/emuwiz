//! The game list must not wait for the setup check: the check (about 30 s on
//! a big library) runs beside the queue, everything the list needs does not.
use super::*;

#[test]
fn the_setup_check_runs_beside_the_queue_and_the_list_does_not() {
    assert!(runs_beside_the_queue(&Command::EnvironmentCheck));
    // What fills the game list and the page state stays in order on the queue.
    assert!(!runs_beside_the_queue(&Command::Restore));
    assert!(!runs_beside_the_queue(&Command::LoadRepairHistory));
}
