//! Cheat Finder emulator adapters for the `archivefs-memscan` engine.
//!
//! Phase 1 is read-only: adapters read memory, pause, resume and step
//! frames. Nothing here writes emulator memory, loads or saves a state, or
//! changes a user setting. Results are stage 1 ("address found, not tested").

pub mod assistant_fallbacks;
pub mod assistant_goals;
pub mod banked;
pub mod cheat_export;
pub mod cheat_store;
pub mod cht_add;
pub mod code_export;
pub mod core_ram;
pub mod disc_key;
pub mod finder;
pub mod gdb_remote;
pub mod kept_log;
pub mod lane;
pub mod leftovers;
pub mod native_export;
pub mod native_undo;
pub mod pine;
pub mod play_cheats;
pub mod play_protect;
pub mod profiles;
pub mod progress;
pub mod published;
pub mod retroarch_stdin;
pub mod rpcs3_backend;
pub mod rpcs3_session;
pub mod rpcs3_work;
pub mod running_guard;
pub mod scratch_cleanup;
pub mod script;
pub mod standalone;
pub mod state_op;
pub mod verified_builds;
pub mod work_session;
pub mod workshop;
pub mod write;
pub mod write_op;
pub mod xbox_disc_key;
pub mod xemu_backend;
pub mod xemu_qmp;
pub mod xemu_session;
pub mod xemu_work;
pub mod xenia_backend;
