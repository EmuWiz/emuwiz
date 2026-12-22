//! One Cheat Finder run (Tier B: orchestration only).
//!
//! Picks nothing by itself: the caller names a [`Profile`]. This file
//! launches the session through the reviewed adapter, applies the profile
//! only when this session's memory matches it ([`apply_profile`]), runs the
//! read-only search commands of [`super::script`] through the memscan
//! engine, and words each result in plain English and JSON. It never writes
//! memory, and every result is stage 1: "address found, not tested".
//!
//! The session's scratch folder comes from [`ScratchFolder`]; it is
//! discarded only after RetroArch and its bus have stopped, and every
//! closing message says what really happened to it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use archivefs_memscan::{
    Attr, BackendError, BackendReport, BankIdentity, ByteOrder, Cancellation, CandidateLimits,
    CandidateSet, Capabilities, CapabilityStatus, ContentIdentity, FrameBasis, FrameCount,
    InitialScan, MemoryBackend, MemoryDomain, MemoryKind, Narrow, NoProgress, Provenance,
    ReadOptions, ReadReply, Region, RegionId, ResultStage, ScanSpec, Snapshot, SnapshotOptions,
    Value, ValueType, Writability, initial_scan, narrow, read_range, take_snapshot,
};
use serde_json::{Value as Json, json};

use super::cheat_store::CheatStore;
use super::kept_log::{self, KEPT_LOG_LINES};
use super::profiles::{Area, Basis, Profile, core_stem};
use super::retroarch_stdin::build_check;
use super::retroarch_stdin::bus::DBUS_DAEMON;
use super::retroarch_stdin::{
    CLOSED_NOTICE, CoreOption, FinderEnvironment, FinderLaunch, FinderSession, FinderStartError,
    SeedCheck, SessionStop, StdinOptions, StopOutcome, WitnessState,
};
use super::scratch_cleanup::{Discard, ScratchFolder};
use super::script::{Command, Compare, HELP, Start};
use super::verified_builds::VerifiedBuilds;
use super::workshop::Workshop;
use super::write::Span;

/// What the run is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Start, describe memory and frame counting, close.
    Probe,
    /// Search with commands.
    Find,
}

/// Everything needed to start a run.
#[derive(Debug, Clone)]
pub struct FinderArgs {
    pub profile: &'static Profile,
    pub mode: Mode,
    pub retroarch: PathBuf,
    pub core: PathBuf,
    /// The game file: only read, copied into scratch by the session.
    pub content: PathBuf,
    pub seed_config: Option<PathBuf>,
    pub firmware: Vec<PathBuf>,
    /// Where the session folder is created (see [`ScratchFolder::create`]).
    pub scratch_parent: PathBuf,
    pub environment: FinderEnvironment,
    /// Diagnostic: no profile frame counter and no counter search, so frame
    /// steps are never verified. Off by default.
    pub blind: bool,
    /// On a start failure, return the tail of RetroArch's output (see
    /// [`retroarch_output_tail`]) for display. The CLI sets it only with
    /// `--debug`; the GUI always.
    pub diagnostics: bool,
    /// Where RetroArch's output is kept when a session fails
    /// ([`kept_log`]); `Err`: why there is no such folder (reported, never
    /// silently skipped).
    pub kept_logs: Result<PathBuf, String>,
    /// Start from the player's own save or state (copied; owner
    /// 2026-12-02). `None`: a new game.
    pub progress: Option<super::retroarch_stdin::session::FinderProgress>,
}

/// `$XDG_CACHE_HOME/emuwiz/cheat-finder` (absolute values only), else
/// `$HOME/.cache/emuwiz/cheat-finder`.
pub fn default_scratch_parent() -> Result<PathBuf, String> {
    let base = match std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => match std::env::var_os("HOME").map(PathBuf::from) {
            Some(h) if h.is_absolute() => h.join(".cache"),
            _ => return Err("neither XDG_CACHE_HOME nor HOME is an absolute path".into()),
        },
    };
    Ok(base.join("emuwiz").join("cheat-finder"))
}

/// The folder the session folder goes in.
///
/// - Given with `--scratch-parent`: used exactly as given, never created and
///   never resolved, so the cleanup's strict real-path check refuses a path
///   that runs through a link.
/// - The default: created (0700) if missing, resolved once to its real path,
///   and required to be a directory owned by this user. A home or cache
///   folder that is itself a link therefore still works, and only the
///   resolved path is used from here on.
pub fn scratch_parent(
    given: Option<PathBuf>,
    default: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    if let Some(p) = given {
        return Ok(p);
    }
    let path = default()?;
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let real = std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = std::fs::symlink_metadata(&real).map_err(|e| format!("{}: {e}", real.display()))?;
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() || std::os::unix::fs::MetadataExt::uid(&meta) != me {
        return Err(format!(
            "{} is not a folder owned by this user, so the finder will not use it",
            real.display()
        ));
    }
    if real != path {
        log::info!(
            "cheat finder: scratch parent {} resolved to {}",
            path.display(),
            real.display()
        );
    }
    Ok(real)
}

/// Most lines kept from each RetroArch output source.
pub const OUTPUT_TAIL_LINES: usize = 40;
/// Most bytes read from the end of each log file.
const OUTPUT_TAIL_BYTES: u64 = 256 * 1024;

/// Most log files read from `scratch/logs` (each at most 256 KiB), so the
/// tail is bounded in memory too.
pub const OUTPUT_TAIL_FILES: usize = 8;

fn last_lines(bytes: &[u8], max_lines: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    // Shown on screen and kept on disk: never a line that may hold a
    // credential.
    kept_log::redact_credentials(&lines[lines.len().saturating_sub(max_lines)..].join("\n"))
}

/// The last lines of RetroArch's standard error and of each log file in
/// the session's `scratch/logs` folder, read before scratch is discarded.
/// Only regular files directly in `logs/` are read, opened without
/// following links or blocking, and only their last 256 KiB. `logs` itself
/// is opened once without following a link, and the files are listed and
/// opened relative to that open folder, so a `logs` replaced by a link (or
/// swapped while it is read) never leads outside scratch.
pub fn retroarch_output_tail(scratch: &Path, stderr: &[u8], max_lines: usize) -> String {
    use std::ffi::CString;
    use std::io::{Read, Seek, SeekFrom};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    let mut out = String::new();
    let err = last_lines(stderr, max_lines);
    if !err.is_empty() {
        let _ = write!(out, "--- RetroArch standard error (last lines):\n{err}\n");
    }
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(scratch.join("logs"));
    // Listed through the open folder itself (/proc/self/fd names the opened
    // folder, not the path), so the names come from the folder checked above.
    let mut names: Vec<std::ffi::OsString> = match &dir {
        Ok(dir) => std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))
            .map(|d| d.filter_map(|e| e.ok().map(|e| e.file_name())).collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    names.sort();
    if names.len() > OUTPUT_TAIL_FILES {
        let _ = writeln!(
            out,
            "--- {} more log files were not read (at most {OUTPUT_TAIL_FILES})",
            names.len() - OUTPUT_TAIL_FILES
        );
        names.truncate(OUTPUT_TAIL_FILES);
    }
    for name in names {
        let (Ok(dir), Ok(c_name)) = (&dir, CString::new(name.as_bytes())) else {
            continue;
        };
        // SAFETY: openat gets a valid open folder fd and a NUL-terminated
        // name; an fd >= 0 it returns is new, and only this File owns it.
        let mut file = unsafe {
            let fd = libc::openat(
                dir.as_raw_fd(),
                c_name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            );
            if fd < 0 {
                continue;
            }
            std::fs::File::from_raw_fd(fd)
        };
        let Ok(meta) = file.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let start = meta.len().saturating_sub(OUTPUT_TAIL_BYTES);
        let mut bytes = Vec::new();
        if file.seek(SeekFrom::Start(start)).is_err()
            || file
                .take(OUTPUT_TAIL_BYTES)
                .read_to_end(&mut bytes)
                .is_err()
        {
            continue;
        }
        let name = name.to_string_lossy();
        let _ = write!(
            out,
            "--- RetroArch log {name} (last lines):\n{}\n",
            last_lines(&bytes, max_lines)
        );
    }
    if out.is_empty() {
        out.push_str("RetroArch wrote no output the finder could read.");
    }
    out
}

/// One message for people, with its JSON form.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub json: Json,
}

/// Refuses before anything starts: unsupported profiles, and `find` on a
/// profile that only allows `probe`.
pub fn refusal(profile: &Profile, mode: Mode) -> Option<&'static str> {
    profile.start_refusal().or(match mode {
        Mode::Find => profile.search_refusal(),
        Mode::Probe => None,
    })
}

/// Refusal when the core to be launched is not the profile's own core. A
/// profile is matched by the launched core file only, never by the system
/// name, so a mismatch is refused before anything starts.
pub fn core_refusal(profile: &Profile, core: &Path) -> Option<String> {
    (core_stem(core) != Some(profile.core_file)).then(|| {
        format!(
            "The {} profile is for the {} core, but the core to be launched is {}. Nothing \
             was started.",
            profile.title,
            profile.core_file,
            core.display()
        )
    })
}

/// The core RetroArch will load: `core` with every link followed. The real
/// file must be a regular file named as the profile's own core,
/// `<core>.so` or a versioned `<core>.so.<digits>(.<digits>)*`, so a link named after
/// one core that points at another core is refused. The resolved path is
/// the one launched, so the file checked is the file loaded. (A swap of
/// that file between this check and RetroArch's load is not prevented; the
/// system cores folder is root-owned.)
pub fn resolve_core(profile: &Profile, core: &Path) -> Result<PathBuf, String> {
    if let Some(r) = core_refusal(profile, core) {
        return Err(r);
    }
    let refuse = |what: String| {
        format!(
            "The {} profile is for the {} core, but {} {what}. Nothing was started.",
            profile.title,
            profile.core_file,
            core.display()
        )
    };
    let real = std::fs::canonicalize(core).map_err(|e| match std::fs::read_link(core) {
        Ok(target) => refuse(format!(
            "points to {}, which does not exist ({e})",
            target.display()
        )),
        Err(_) => refuse(format!("cannot be found ({e})")),
    })?;
    let points = |what: &str| refuse(format!("points to {}, {what}", real.display()));
    match std::fs::metadata(&real) {
        Ok(m) if m.is_file() => {}
        _ => return Err(points("which is not a regular file")),
    }
    let name = real.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if !is_core_file_name(name, profile.core_file) {
        return Err(points("which is a different core"));
    }
    Ok(real)
}

/// `<core_file>.so` or `<core_file>.so.<digits>(.<digits>)*`, nothing else.
fn is_core_file_name(name: &str, core_file: &str) -> bool {
    match name
        .strip_prefix(core_file)
        .and_then(|rest| rest.strip_prefix(".so"))
    {
        Some("") => true,
        Some(rest) => rest.strip_prefix('.').is_some_and(|v| {
            v.split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        }),
        None => false,
    }
}

/// The adapter options for this profile. `blind` removes the profile's
/// frame counter and the counter search.
pub fn stdin_options(profile: &Profile, blind: bool) -> StdinOptions {
    let mut options = StdinOptions::new(profile.core_file, profile.discovery);
    options.input_polling = profile.input_polling;
    options.core_ram = super::core_ram::binding(profile.id);
    if blind {
        options.frame_witness = None;
        options.witness_search = None;
    } else {
        options.frame_witness = profile.witness;
    }
    options
}

/// The profile's core options, each through the adapter's allowlist.
pub fn core_options(profile: &Profile) -> Result<Vec<CoreOption>, String> {
    profile
        .core_options
        .iter()
        .map(|(name, value)| CoreOption::from_pair(name, value))
        .collect()
}

fn provenance(basis: Basis) -> Provenance {
    match basis {
        Basis::Spike | Basis::Adapter | Basis::Source => Provenance::VerifiedProfile,
        Basis::NotMeasured => Provenance::NotReported,
    }
}

/// Checks this session's memory against `profile` and returns the labelled
/// regions to search, or why the profile does not apply. Refuses when the
/// map is not exactly the required ranges plus whole optional ones, or a
/// byte check fails. Optional areas that are absent are left out.
pub fn apply_profile(
    profile: &Profile,
    backend: &mut dyn MemoryBackend,
) -> Result<Vec<Region>, String> {
    let found: Vec<Region> = backend.regions().to_vec();
    let runs: Vec<(u64, u64)> = found.iter().map(|r| (r.start, r.len)).collect();
    if !profile.map_matches(&runs) {
        return Err(format!(
            "this game's memory does not look like the {} profile expects (found {}), so the \
             finder will not label or search it",
            profile.title,
            ranges_text(&runs)
        ));
    }
    for check in profile.checks {
        let region = found
            .iter()
            .find(|r| r.contains_range(check.address, check.bytes.len() as u64))
            .ok_or_else(|| format!("{}: not in the memory map", check.what))?;
        let read = read_range(
            backend,
            region,
            check.address,
            check.bytes.len() as u64,
            &ReadOptions::default(),
            &NoProgress,
            &Cancellation::new(),
        )
        .map_err(|e| format!("{}: could not be read ({e:?})", check.what))?;
        if read.bytes != check.bytes {
            return Err(format!(
                "{} does not match at {:#06x} (found {}), so this is not the machine the {} \
                 profile describes",
                check.what,
                check.address,
                hex_bytes(&read.bytes),
                profile.title
            ));
        }
    }
    let (order, order_basis) = profile.byte_order;
    let byte_order = match order_basis {
        Basis::NotMeasured => Attr::new(ByteOrder::Unknown, Provenance::NotReported),
        basis => Attr::new(order, provenance(basis)),
    };
    let mut regions = Vec::new();
    if !profile.window.is_empty() {
        // Memory mapped while the game runs: each part found is labelled by
        // the area that holds it, and keeps its own start and length.
        for host in &found {
            let area = profile
                .areas
                .iter()
                .find(|a| host.start >= a.start && host.start + host.len <= a.start + a.len)
                .ok_or_else(|| "part of the game's memory belongs to no known area".to_string())?;
            let mut region = region_for(RegionId(regions.len() as u32), area, byte_order, host);
            region.start = host.start;
            region.len = host.len;
            regions.push(region);
        }
        return Ok(regions);
    }
    for area in profile.areas {
        let Some(host) = found
            .iter()
            .find(|r| r.contains_range(area.start, area.len))
        else {
            continue; // an optional area this game does not have
        };
        regions.push(region_for(
            RegionId(regions.len() as u32),
            area,
            byte_order,
            host,
        ));
    }
    Ok(regions)
}

/// Adds banks without a window to the regions searched, numbered after the
/// others, and records which bank the 0xC000 window is.
fn add_banks(regions: &mut Vec<Region>, high: u8, hidden: Vec<Region>) {
    for r in regions.iter_mut().filter(|r| r.start == 0xC000) {
        r.bank = Attr::new(
            BankIdentity::Banked {
                selector_known: true,
                bank: Some(high.into()),
            },
            Provenance::VerifiedProfile,
        );
    }
    for mut r in hidden {
        r.id = RegionId(regions.len() as u32);
        regions.push(r);
    }
}

/// How much of the searched memory can be changed and how much can only be
/// read, in words; `None` when all of it can be changed.
fn read_only_part(regions: &[Region], changeable: &[Span]) -> Option<String> {
    let (mut change, mut read) = (0u64, 0u64);
    for r in regions.iter().filter(|r| searched(r)) {
        let end = r.start + r.len;
        let here: u64 = changeable
            .iter()
            .map(|s| {
                end.min(s.end)
                    .saturating_sub(r.start.max(u64::from(s.start)))
            })
            .sum();
        change += here;
        read += r.len.saturating_sub(here);
    }
    (read > 0).then(|| {
        format!(
            "Of the memory searched, {} can be changed and {} can only be read. Each place \
             found says which it is.",
            size_text(change),
            size_text(read)
        )
    })
}

/// For people: what the memory at `address` is.
fn place_name(profile: &Profile, address: u64) -> &'static str {
    profile
        .area_at(address)
        .map(|a| a.name)
        .or_else(|| super::banked::hidden_name(address))
        .unwrap_or("memory")
}

fn region_for(id: RegionId, area: &Area, byte_order: Attr<ByteOrder>, host: &Region) -> Region {
    let p = provenance(area.labels);
    Region {
        id,
        start: area.start,
        len: area.len,
        domain: Attr::new(area.domain, p),
        bank: Attr::new(area.bank, p),
        kind: Attr::new(area.kind, p),
        byte_order,
        writable: Attr::new(Writability::Unknown, Provenance::NotReported),
        block_size: host.block_size,
    }
}

/// A backend whose regions are the profile's labelled areas. Everything
/// else goes to the session's own backend unchanged.
pub struct ProfiledBackend<'a> {
    inner: &'a mut dyn MemoryBackend,
    regions: &'a [Region],
}

impl<'a> ProfiledBackend<'a> {
    pub fn new(inner: &'a mut dyn MemoryBackend, regions: &'a [Region]) -> Self {
        Self { inner, regions }
    }
}

impl MemoryBackend for ProfiledBackend<'_> {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        self.inner.probe()
    }
    fn regions(&self) -> &[Region] {
        self.regions
    }
    fn capabilities(&self) -> &Capabilities {
        self.inner.capabilities()
    }
    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.inner.identity()
    }
    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        self.inner.read(addr, max_len)
    }
    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        self.inner.frame_count()
    }
    fn is_paused(&mut self) -> Result<bool, BackendError> {
        self.inner.is_paused()
    }
    fn pause(&mut self) -> Result<(), BackendError> {
        self.inner.pause()
    }
    fn resume(&mut self) -> Result<(), BackendError> {
        self.inner.resume()
    }
    fn frame_advance(&mut self) -> Result<(), BackendError> {
        self.inner.frame_advance()
    }
}

/// Regions searched: RAM, and memory of unknown kind. ROM and I/O never.
pub fn searched(region: &Region) -> bool {
    matches!(region.kind.value, MemoryKind::Ram | MemoryKind::Unknown)
}

fn bank_known(region: &Region) -> bool {
    matches!(
        region.bank.value,
        BankIdentity::Fixed
            | BankIdentity::Banked {
                selector_known: true,
                bank: Some(_)
            }
    )
}

fn domain_name(d: MemoryDomain) -> &'static str {
    match d {
        MemoryDomain::CpuBus => "cpu_bus",
        MemoryDomain::SystemRam => "system_ram",
        MemoryDomain::WorkRam => "work_ram",
        MemoryDomain::HighRam => "high_ram",
        MemoryDomain::VideoRam => "video_ram",
        MemoryDomain::Oam => "oam",
        MemoryDomain::CartRam => "cart_ram",
        MemoryDomain::Io => "io",
        MemoryDomain::Unknown => "unknown",
    }
}

fn type_name(t: ValueType) -> &'static str {
    match t {
        ValueType::U8 => "u8",
        ValueType::I8 => "i8",
        ValueType::U16 => "u16",
        ValueType::I16 => "i16",
        ValueType::U32 => "u32",
        ValueType::I32 => "i32",
        ValueType::U64 => "u64",
        ValueType::I64 => "i64",
        ValueType::F32 => "f32",
        ValueType::F64 => "f64",
    }
}

fn value_json(v: Value) -> Json {
    match (v.as_i128(), v.as_f64()) {
        (Some(i), _) => i64::try_from(i)
            .map(Json::from)
            .unwrap_or_else(|_| Json::from(i.to_string())),
        (None, Some(f)) => json!(f),
        _ => Json::Null,
    }
}

fn value_text(v: Value) -> String {
    match (v.as_i128(), v.as_f64()) {
        (Some(i), _) => i.to_string(),
        (None, Some(f)) => f.to_string(),
        _ => "?".into(),
    }
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn ranges_text(ranges: &[(u64, u64)]) -> String {
    if ranges.is_empty() {
        return "no memory".into();
    }
    ranges
        .iter()
        .map(|(s, l)| format!("{s:#06x}-{:#06x}", s + l - 1))
        .collect::<Vec<_>>()
        .join(", ")
}

fn plural(n: u64, one: &str, many: &str) -> String {
    let word = if n == 1 { one } else { many };
    format!("{n} {word}")
}

/// Frame counting as people should read it.
pub fn frames_reply(
    count: Option<FrameCount>,
    witness: Option<WitnessState>,
    blind: bool,
) -> Reply {
    let witness_addr = match witness {
        Some(WitnessState::Trusted { witness, .. }) => Some(format!("{:#06x}", witness.address)),
        _ => None,
    };
    let (state, text) = match count.map(|c| c.basis) {
        Some(FrameBasis::CountedVerified) => (
            "counted_verified",
            "Frame counting: checked (the machine's own frame counter moves with each step)."
                .to_string(),
        ),
        Some(FrameBasis::Reported) => (
            "reported",
            "Frame counting: reported by the emulator.".to_string(),
        ),
        Some(FrameBasis::CountedUnverified) | None => (
            "unverified",
            if blind {
                "Frame counting: not checked (blind run: no frame counter is used).".to_string()
            } else {
                "Frame counting: not checked (nothing confirmed that each step is one frame)."
                    .to_string()
            },
        ),
    };
    Reply {
        text,
        json: json!({"state": state, "witness": witness_addr, "blind": blind}),
    }
}

/// How many rounds keep their memory snapshot for the value history.
pub const KEPT_ROUND_SNAPSHOTS: usize = 64;
/// How many bytes of round snapshots are kept in total. Past either limit
/// the oldest snapshots are dropped and their values show as unknown, so a
/// long search, or a core with a big memory map, stays bounded.
///
/// The search itself needs three snapshots: the last check, the one before
/// it, and the one Undo would go back to. They are shared with the newest
/// three rounds, not copied. A snapshot is at most memscan's
/// `DEFAULT_SNAPSHOT_LIMIT` (64 MiB), so at least four rounds always fit,
/// and between answers the whole search holds at most this many snapshot
/// bytes (256 MiB). While an answer or a new start is being worked out, its
/// new snapshot is held on top of that (320 MiB). For a moment while
/// memscan takes that snapshot, one memory area is held twice: memscan reads
/// the area into one buffer and then copies it into the snapshot's chunks,
/// and an area is at most the snapshot limit too. So the short peak is at
/// most about 384 MiB (256 + 64 + 64). Candidate sets are not counted here;
/// each is bounded by memscan's `CandidateLimits`.
pub const KEPT_ROUND_SNAPSHOT_BYTES: u64 = 256 * 1024 * 1024;

/// The start of a search, or one answer, and what it left.
#[derive(Debug, Clone)]
struct Round {
    /// `None` for the start.
    answer: Option<Compare>,
    command: String,
    survivors: u64,
    /// Shared with `Search::last`/`previous`/the undo point, never copied.
    snapshot: Option<Arc<Snapshot>>,
}

/// What the last answer replaced, so it can be taken back once. The
/// snapshot it compared from is `Search::previous` after the answer.
#[derive(Debug, Clone)]
struct UndoPoint {
    set: CandidateSet,
    previous: Option<Arc<Snapshot>>,
}

/// The search state of one run. Independent of the transport, so it is
/// tested against the engine's fake backend.
pub struct Search {
    profile: &'static Profile,
    identity: ContentIdentity,
    order: Option<ByteOrder>,
    set: Option<CandidateSet>,
    previous: Option<Arc<Snapshot>>,
    last: Option<Arc<Snapshot>>,
    blind: bool,
    /// Round 0 is the start; one more per answer.
    rounds: Vec<Round>,
    undo: Option<UndoPoint>,
    /// [`KEPT_ROUND_SNAPSHOT_BYTES`]; smaller in tests.
    round_bytes_limit: u64,
    /// The memory this session can change. `None`: not known, or nothing can
    /// be changed (the start of the session says which).
    pub(super) changeable: Option<Vec<Span>>,
}

fn engine_error(e: impl std::fmt::Debug) -> String {
    format!("the search could not be done: {e:?}")
}

impl Search {
    pub fn new(profile: &'static Profile, identity: ContentIdentity, blind: bool) -> Self {
        Self {
            profile,
            identity,
            order: None,
            set: None,
            previous: None,
            last: None,
            blind,
            rounds: Vec::new(),
            undo: None,
            // Four of the largest snapshots this profile may take.
            round_bytes_limit: KEPT_ROUND_SNAPSHOT_BYTES.max(4 * profile.snapshot_bytes()),
            changeable: None,
        }
    }

    /// Whether the value at `address` can be changed, or only read.
    fn can_change(&self, address: u64, width: usize) -> Option<bool> {
        let spans = self.changeable.as_ref()?;
        Some(u32::try_from(address).is_ok_and(|address| {
            let place = Span::of(address, width as u32);
            spans.iter().any(|span| span.contains(&place))
        }))
    }

    /// Adds a round, then drops the oldest round snapshots until at most
    /// [`KEPT_ROUND_SNAPSHOTS`] are kept and they hold at most
    /// `round_bytes_limit` bytes together (a single snapshot bigger than
    /// that is not kept at all).
    fn push_round(&mut self, round: Round) {
        self.rounds.push(round);
        let (mut count, mut bytes) = self
            .rounds
            .iter()
            .filter_map(|r| r.snapshot.as_ref())
            .fold((0usize, 0u64), |(c, b), s| (c + 1, b + s.total_bytes()));
        for r in self.rounds.iter_mut() {
            if count <= KEPT_ROUND_SNAPSHOTS && bytes <= self.round_bytes_limit {
                break;
            }
            if let Some(dropped) = r.snapshot.take() {
                count -= 1;
                bytes -= dropped.total_bytes();
            }
        }
    }

    /// True when every "went down" answer took this place down by exactly
    /// one, and there was at least one such answer. Unknown values (a
    /// dropped snapshot, a float) never count as a match.
    fn down_by_one_each_time(&self, history: &[Option<Value>]) -> bool {
        let mut any = false;
        for (i, round) in self.rounds.iter().enumerate().skip(1) {
            if !matches!(
                round.answer,
                Some(Compare::Decreased | Compare::DecreasedBy(_))
            ) {
                continue;
            }
            any = true;
            // The same integer reading memscan's own DecreasedBy uses.
            let before = history
                .get(i - 1)
                .copied()
                .flatten()
                .and_then(|v| v.as_i128());
            let after = history.get(i).copied().flatten().and_then(|v| v.as_i128());
            match (before, after) {
                (Some(b), Some(a)) if b - a == 1 => {}
                _ => return false,
            }
        }
        any
    }

    fn ensure_paused(b: &mut dyn MemoryBackend) -> Result<(), String> {
        if !b.is_paused().map_err(|e| e.to_string())? {
            b.pause().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// True for a backend that cannot pause its game (standalone PCSX2):
    /// it holds memory still by a memory capture while the game keeps
    /// running. Nothing said to a person may then say "paused".
    fn by_capture(b: &dyn MemoryBackend) -> bool {
        b.capabilities().pause == CapabilityStatus::Unsupported
    }

    fn snapshot(&self, b: &mut dyn MemoryBackend) -> Result<Snapshot, String> {
        // By capture: a new capture for every snapshot (an earlier one is
        // old memory), let go of straight after, so reads are live again.
        let by_capture = Self::by_capture(b);
        if by_capture {
            b.resume().map_err(|e| e.to_string())?;
            b.pause().map_err(|e| e.to_string())?;
            let taken = self.snapshot_held(b);
            let _ = b.resume();
            return taken;
        }
        Self::ensure_paused(b)?;
        self.snapshot_held(b)
    }

    fn snapshot_held(&self, b: &mut dyn MemoryBackend) -> Result<Snapshot, String> {
        let selection: Vec<RegionId> = b
            .regions()
            .iter()
            .filter(|r| searched(r))
            .map(|r| r.id)
            .collect();
        take_snapshot(
            b,
            &self.identity,
            Some(&selection),
            &SnapshotOptions {
                max_total_bytes: self.profile.snapshot_bytes(),
                ..SnapshotOptions::default()
            },
            &NoProgress,
            &Cancellation::new(),
        )
        .map_err(engine_error)
    }

    fn frames(b: &mut dyn MemoryBackend, blind: bool) -> Reply {
        frames_reply(b.frame_count().ok().flatten(), None, blind)
    }

    /// Runs one command. `Help` and `Quit` are answered here too; closing
    /// the session is the caller's job.
    pub fn run(&mut self, b: &mut dyn MemoryBackend, cmd: &Command) -> Result<Reply, String> {
        match *cmd {
            Command::Help => Ok(Reply {
                text: HELP.into(),
                json: json!({"event": "help"}),
            }),
            // Answered by the workshop ([`FinderRun::run`]); a search alone
            // (tests, probes) never changes the game.
            Command::SetValue { .. }
            | Command::ReadAt { .. }
            | Command::RestoreOriginal { .. }
            | Command::UndoWrite
            | Command::Writes
            | Command::Seen { .. }
            | Command::Save { .. }
            | Command::Freeze { .. }
            | Command::Unfreeze { .. }
            | Command::SaveState
            | Command::RestoreState
            | Command::Saved
            | Command::Apply(_)
            | Command::Release(_)
            | Command::ReleaseRestore { .. }
            | Command::Rename { .. }
            | Command::Delete(_)
            | Command::Export { .. }
            | Command::Import(_)
            | Command::Code { .. }
            | Command::RetroArchCht(_)
            | Command::Pick { .. }
            | Command::AllowFreezes
            | Command::ApplyPicked
            | Command::Reverify(_) => Err("changing values is not available here".into()),
            Command::Quit => Ok(Reply {
                text: "Closing the finder.".into(),
                json: json!({"event": "quit"}),
            }),
            Command::Order(order) => {
                self.order = Some(order);
                let word = if order == ByteOrder::Big {
                    "big"
                } else {
                    "little"
                };
                Ok(Reply {
                    text: format!(
                        "Byte order {word}-endian will be used from the next start (chosen by \
                         you, not measured)."
                    ),
                    json: json!({"event": "order", "order": word, "basis": "user_choice"}),
                })
            }
            Command::Play | Command::Pause if Self::by_capture(b) => Ok(Reply {
                text: "The game keeps running here: it cannot be paused from Cheat Finder. Each \
                       search takes a memory capture by itself (Capture Memory)."
                    .into(),
                json: json!({"event": "running", "held_still_by": "capture"}),
            }),
            Command::Play => {
                b.resume().map_err(|e| e.to_string())?;
                Ok(Reply {
                    text: "Playing. Type pause (or a search command) when ready.".into(),
                    json: json!({"event": "play"}),
                })
            }
            Command::Pause => {
                Self::ensure_paused(b)?;
                Ok(Reply {
                    text: "Paused.".into(),
                    json: json!({"event": "pause"}),
                })
            }
            Command::Step(n) => {
                Self::ensure_paused(b)?;
                for _ in 0..n {
                    b.frame_advance().map_err(|e| e.to_string())?;
                }
                let frames = Self::frames(b, self.blind);
                Ok(Reply {
                    text: format!(
                        "Stepped {}. Paused. {}",
                        plural(n.into(), "frame", "frames"),
                        frames.text
                    ),
                    json: json!({"event": "step", "frames_stepped": n, "frames": frames.json}),
                })
            }
            Command::Start { ty, start } => self.start(b, ty, start),
            Command::Compare(compare) => self.compare(b, compare),
            Command::List(limit) => self.list(b, limit),
            Command::Undo => self.undo(b),
        }
    }

    fn spec(&self, b: &dyn MemoryBackend, ty: ValueType) -> Result<ScanSpec, String> {
        let unknown_order = b
            .regions()
            .iter()
            .any(|r| searched(r) && r.byte_order.value == ByteOrder::Unknown);
        if ty.width() > 1 && self.order.is_none() && unknown_order {
            return Err(format!(
                "the {} profile does not know this machine's byte order. Say \"order little\" \
                 or \"order big\" first, then start again.",
                self.profile.title
            ));
        }
        Ok(ScanSpec {
            byte_order: self.order,
            ..ScanSpec::new(ty)
        })
    }

    fn start(
        &mut self,
        b: &mut dyn MemoryBackend,
        ty: ValueType,
        start: Start,
    ) -> Result<Reply, String> {
        let spec = self.spec(b, ty)?;
        let snapshot = self.snapshot(b)?;
        let mode = match start {
            Start::Unknown => InitialScan::Unknown,
            Start::Exact(v) => InitialScan::Exact(v),
        };
        let set = initial_scan(
            &snapshot,
            &spec,
            &mode,
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .map_err(engine_error)?;
        let what = match start {
            Start::Unknown => format!("start {} unknown", type_name(ty)),
            Start::Exact(v) => format!("start {} exact {}", type_name(ty), value_text(v)),
        };
        let survivors = set.len();
        // The new search replaces the old one only now that it has started:
        // a failed start leaves the old search as it was. The old rounds,
        // undo point and snapshots go before the new snapshot is kept.
        self.rounds.clear();
        self.undo = None;
        self.previous = None;
        self.set = Some(set);
        let snapshot = Arc::new(snapshot);
        self.last = Some(Arc::clone(&snapshot));
        self.push_round(Round {
            answer: None,
            command: what.clone(),
            survivors,
            snapshot: Some(snapshot),
        });
        Ok(self.scan_reply(b, &what))
    }

    fn compare(&mut self, b: &mut dyn MemoryBackend, compare: Compare) -> Result<Reply, String> {
        let (Some(set), Some(last)) = (self.set.as_ref(), self.last.as_ref()) else {
            return Err("start a search first (for example: start u8 unknown)".into());
        };
        let current = self.snapshot(b)?;
        let (mode, what) = match compare {
            Compare::Same => (Narrow::Unchanged, "same".to_string()),
            Compare::Changed => (Narrow::Changed, "changed".to_string()),
            Compare::Increased => (Narrow::Increased, "increased".to_string()),
            Compare::Decreased => (Narrow::Decreased, "decreased".to_string()),
            Compare::IncreasedBy(v) => (
                Narrow::IncreasedBy(v),
                format!("increased-by {}", value_text(v)),
            ),
            Compare::DecreasedBy(v) => (
                Narrow::DecreasedBy(v),
                format!("decreased-by {}", value_text(v)),
            ),
            Compare::Exact(v) => (Narrow::Exact(v), format!("exact {}", value_text(v))),
        };
        let next = narrow(
            set,
            last,
            &current,
            &mode,
            &CandidateLimits::default(),
            &Cancellation::new(),
        )
        .map_err(engine_error)?;
        let survivors = next.len();
        let replaced = self.set.replace(next).expect("checked above");
        self.undo = Some(UndoPoint {
            set: replaced,
            previous: self.previous.take(),
        });
        let current = Arc::new(current);
        self.previous = self.last.replace(Arc::clone(&current));
        self.push_round(Round {
            answer: Some(compare),
            command: what.clone(),
            survivors,
            snapshot: Some(current),
        });
        Ok(self.scan_reply(b, &what))
    }

    /// Takes back the last answer: the places, the snapshot the next answer
    /// is compared with, and the round list are as they were before it.
    /// The game is not touched. Only one answer can be taken back.
    fn undo(&mut self, b: &mut dyn MemoryBackend) -> Result<Reply, String> {
        if self.set.is_none() {
            return Err("start a search first (for example: start u8 unknown)".into());
        }
        let Some(point) = self.undo.take() else {
            return Err("Nothing to take back: only your last answer can be undone, once.".into());
        };
        let undone = self.rounds.pop().expect("an answer has its round");
        self.last = self.previous.take();
        self.previous = point.previous;
        self.set = Some(point.set);
        let mut reply = self.scan_reply(b, "undo");
        reply.text = format!(
            "Took back your last answer ({}). Your next answer is compared with the check \
             before it. {}",
            undone.command, reply.text
        );
        reply.json["event"] = json!("undo");
        reply.json["undone"] = json!(undone.command);
        Ok(reply)
    }

    fn list(&mut self, b: &mut dyn MemoryBackend, limit: usize) -> Result<Reply, String> {
        if self.set.is_none() {
            return Err("start a search first (for example: start u8 unknown)".into());
        }
        let mut reply = self.scan_reply_limited(b, "list", limit);
        reply.json["event"] = json!("list");
        Ok(reply)
    }

    fn scan_reply(&self, b: &mut dyn MemoryBackend, command: &str) -> Reply {
        self.scan_reply_limited(b, command, 5)
    }

    fn value_in(
        snapshot: Option<&Snapshot>,
        region: &Region,
        addr: u64,
        spec: &ScanSpec,
    ) -> Option<Value> {
        let rs = snapshot?.region(region.id)?;
        let mut buf = vec![0u8; spec.value_type.width()];
        rs.read_at(addr, &mut buf).then_some(())?;
        let order = spec.byte_order.unwrap_or(region.byte_order.value);
        Value::decode(spec.value_type, &buf, order)
    }

    /// The result of a scan, shown as at most `limit` places.
    fn scan_reply_limited(&self, b: &mut dyn MemoryBackend, command: &str, limit: usize) -> Reply {
        let set = self.set.as_ref().expect("a search is running");
        let spec = *set.spec();
        let regions = b.regions().to_vec();
        let survivors = set.len();
        let mut shown = Vec::new();
        let mut lines = String::new();
        let mut all_banks_known = true;
        for c in set.iter().take(limit) {
            let Some(region) = regions.iter().find(|r| r.id == c.region) else {
                continue;
            };
            let area = place_name(self.profile, c.address);
            let known = bank_known(region);
            all_banks_known &= known;
            let now = Self::value_in(self.last.as_deref(), region, c.address, &spec);
            let before = Self::value_in(self.previous.as_deref(), region, c.address, &spec);
            // Only for the places shown here (at most `limit`), read from the
            // kept round snapshots; never worked out for the whole set.
            let history: Vec<Option<Value>> = self
                .rounds
                .iter()
                .map(|r| Self::value_in(r.snapshot.as_deref(), region, c.address, &spec))
                .collect();
            let down_by_one = self.down_by_one_each_time(&history);
            let history_text = if command == "list" && history.len() > 1 {
                let values: Vec<String> = history
                    .iter()
                    .map(|v| v.map(value_text).unwrap_or_else(|| "?".into()))
                    .collect();
                format!(
                    "; each round {}{}",
                    values.join(" -> "),
                    if down_by_one {
                        " (went down by exactly 1 each time)"
                    } else {
                        ""
                    }
                )
            } else {
                String::new()
            };
            let can_change = self.can_change(c.address, spec.value_type.width());
            let _ = writeln!(
                lines,
                "  {} ({}, {}{}){}: now {}{}{}",
                u32::try_from(c.address).map_or_else(
                    |_| format!("{:#06x}", c.address),
                    |a| super::published::label(self.profile.id, a)
                ),
                plural(spec.value_type.width() as u64, "byte", "bytes"),
                area,
                match can_change {
                    Some(true) => ", can be changed",
                    Some(false) => ", can only be read",
                    None => "",
                },
                if known { "" } else { ", bank unknown" },
                now.map(value_text).unwrap_or_else(|| "?".into()),
                before
                    .map(|v| format!(", was {}", value_text(v)))
                    .unwrap_or_default(),
                history_text,
            );
            shown.push(json!({
                "address": format!("{:#06x}", c.address),
                "published": u32::try_from(c.address).ok().and_then(|a| {
                    let p = super::published::for_profile(self.profile.id)?;
                    Some(format!("{:08X}", p.published(a)?))
                }),
                "region": area,
                "domain": domain_name(region.domain.value),
                "bank_known": known,
                "can_change": can_change,
                "type": type_name(spec.value_type),
                "value": now.map(value_json).unwrap_or(Json::Null),
                "previous": before.map(value_json).unwrap_or(Json::Null),
                "history": history
                    .iter()
                    .map(|v| v.map(value_json).unwrap_or(Json::Null))
                    .collect::<Vec<_>>(),
                "down_by_one_each_time": down_by_one,
            }));
        }
        let frames = frames_reply(b.frame_count().ok().flatten(), None, self.blind);
        let mut text = match survivors {
            0 => "No place matched every step. Type start to begin again.".to_string(),
            1 => {
                let line = lines.trim_start().trim_end().to_string();
                let mut t = format!(
                    "1 place left: {line}\nIt's the only place that matched what you did. It is \
                     an address only: it has not been tested by changing it, so it is not a \
                     cheat. It belongs to this core ({}) and may differ elsewhere.",
                    self.profile.title
                );
                if !all_banks_known {
                    t.push_str(
                        " Its memory bank is not known, so the same address may hold something \
                         else later.",
                    );
                }
                t
            }
            n => {
                let mut t = format!("{} still match.", plural(n, "place", "places"));
                if !lines.is_empty() {
                    let _ = write!(t, " First {}:\n{}", shown.len(), lines.trim_end());
                }
                t
            }
        };
        if survivors > 0 && frames.json["state"] != "counted_verified" {
            let _ = write!(text, "\n{}", frames.text);
        }
        Reply {
            text,
            json: json!({
                "event": "scan",
                "command": command,
                "survivors": survivors,
                "candidates": shown,
                "stage": "address_discovered",
                "stage_label": ResultStage::AddressDiscovered.label(),
                "bank_known": survivors > 0 && all_banks_known,
                "frames": frames.json,
                "profile": self.profile.id,
                "round": self.rounds.len().saturating_sub(1),
                "rounds": self
                    .rounds
                    .iter()
                    .enumerate()
                    .map(|(i, r)| json!({
                        "round": i,
                        "command": r.command,
                        "survivors": r.survivors,
                    }))
                    .collect::<Vec<_>>(),
                "undo_available": self.undo.is_some(),
            }),
        }
    }
}

/// What the finder says about its memory when a run starts.
pub fn describe(
    profile: &Profile,
    regions: &[Region],
    report: &BackendReport,
    frames: Reply,
) -> Reply {
    let mut searched_bytes = 0;
    let mut searched_ranges = Vec::new();
    let mut skipped = Vec::new();
    for r in regions {
        let name = place_name(profile, r.start);
        let range = format!("{:#06x}-{:#06x}", r.start, r.start + r.len - 1);
        if searched(r) {
            searched_bytes += r.len;
            searched_ranges
                .push(json!({"range": range, "name": name, "bank_known": bank_known(r)}));
        } else {
            skipped.push(format!("{name} {range}"));
        }
    }
    let content = &report.identity.content_name;
    let mut text = format!(
        "Starting the finder for {content} ({}).\nIt runs in its own window. Your real saves and \
         settings are not touched.\nSearching {} of memory",
        profile.title,
        size_text(searched_bytes)
    );
    if !skipped.is_empty() {
        let _ = write!(text, "; not searched: {}", skipped.join(", "));
    }
    text.push('.');
    for note in profile.notes {
        let _ = write!(text, "\nNote: {note}");
    }
    let _ = write!(text, "\n{}", frames.text);
    Reply {
        text,
        json: json!({
            "event": "started",
            "profile": profile.id,
            "backend": {
                "frontend": report.frontend,
                "version": report.frontend_version,
                "core": profile.core_file,
                "system_reported": report.system_label,
            },
            "content": {
                "name": content,
                "crc32": report.identity.content_crc32.map(|c| format!("{c:08x}")),
            },
            "searched": searched_ranges,
            "searched_bytes": searched_bytes,
            "not_searched": skipped,
            "frames": frames.json,
        }),
    }
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 && bytes.is_multiple_of(1024) {
        format!("{} KiB", bytes / 1024)
    } else {
        plural(bytes, "byte", "bytes")
    }
}

/// True when nothing of the session is still running, so its scratch
/// folder may be discarded.
pub fn stopped(outcome: &StopOutcome) -> bool {
    outcome.exited()
}

/// The closing sentence: the adapter's notice when the scratch folder was
/// really removed, otherwise the same news with where the folder was kept.
pub fn closing_notice(retroarch: &StopOutcome, discard: &Discard) -> String {
    match discard {
        Discard::Removed { .. } => retroarch.notice().to_string(),
        Discard::Kept { folder, reason } | Discard::PartlyRemoved { folder, reason, .. } => {
            let what = if matches!(discard, Discard::Kept { .. }) {
                "was kept in"
            } else {
                "was only partly removed from"
            };
            let head = match retroarch {
                StopOutcome::AlreadyExited(s) | StopOutcome::ClosedOnQuit(s) if s.success() => {
                    "Finder session closed."
                }
                StopOutcome::AlreadyExited(_) | StopOutcome::ClosedOnQuit(_) => {
                    "The finder stopped unexpectedly."
                }
                StopOutcome::ForceClosed(_) => "The finder had to be force-closed.",
                StopOutcome::Crashed { .. } => {
                    "RetroArch crashed by itself; the finder did not close it."
                }
                StopOutcome::StillRunning { .. } | StopOutcome::Failed(_) => {
                    "The finder is still running. Please close its window yourself."
                }
            };
            format!(
                "{head} Scratch data {what} {} ({reason}). Your real saves were not touched.",
                folder.display()
            )
        }
    }
}

/// True when part of a failed start may still be running, so its scratch
/// folder must be kept: RetroArch or the private bus not confirmed stopped,
/// or a bus that failed to start (as at close, both must be confirmed
/// stopped before anything is discarded).
fn start_may_still_run(e: &FinderStartError) -> bool {
    match e {
        FinderStartError::Connect { stop, bus, .. } => !stopped(stop) || !stopped(bus),
        FinderStartError::Spawn { error, bus } => error.may_still_run() || !stopped(bus),
        FinderStartError::Bus(_) => true,
        // Refused before anything was started.
        FinderStartError::Scratch(_)
        | FinderStartError::Config(_)
        | FinderStartError::CoreInfo(_)
        | FinderStartError::PreparedCopy(_)
        | FinderStartError::Content(_) => false,
    }
}

/// The closing reply of a start that failed after its scratch folder was
/// made. `scratch_removed` is true only when the folder is gone.
fn start_failure_closing(discard: Discard) -> Reply {
    let removed = matches!(discard, Discard::Removed { .. });
    let text = match discard {
        Discard::Removed { .. } => {
            "Scratch data was discarded. Your real saves were not touched.".to_string()
        }
        Discard::Kept { folder, reason } => format!(
            "Scratch data was kept in {} ({reason}). Your real saves were not touched.",
            folder.display()
        ),
        Discard::PartlyRemoved { folder, reason, .. } => format!(
            "Scratch data was only partly removed from {} ({reason}). Your real saves were not \
             touched.",
            folder.display()
        ),
    };
    Reply {
        json: json!({"event": "closed", "notice": text, "scratch_removed": removed}),
        text,
    }
}

fn finish(stop: &SessionStop, scratch: ScratchFolder) -> Reply {
    let discard = if stopped(&stop.retroarch) && stopped(&stop.bus) {
        scratch.discard()
    } else {
        let folder = scratch.folder().to_path_buf();
        log::warn!("cheat finder: scratch folder kept, the session may still be running");
        drop(scratch);
        Discard::Kept {
            folder,
            reason: "the session may still be running".into(),
        }
    };
    let mut text = closing_notice(&stop.retroarch, &discard);
    if let Some(seed) = stop.seed.notice() {
        text = format!("{text} {seed}");
    }
    let removed = matches!(discard, Discard::Removed { .. });
    let seed_unchanged = match stop.seed {
        SeedCheck::NoSeed => Json::Null,
        SeedCheck::Unchanged => Json::Bool(true),
        SeedCheck::Changed | SeedCheck::Unreadable(_) => Json::Bool(false),
    };
    Reply {
        json: json!({
            "event": "closed",
            "notice": text,
            "scratch_removed": removed,
            "seed_unchanged": seed_unchanged,
        }),
        text,
    }
}

/// A started run: session, scratch folder, labelled regions and search.
pub struct FinderRun {
    session: FinderSession,
    scratch: ScratchFolder,
    regions: Vec<Region>,
    search: Search,
    pub started: Reply,
    kept_logs: Result<PathBuf, String>,
    /// Phase 2 W2: Set value, Restore original, undo, saved cheats.
    workshop: Workshop,
}

/// Keeps RetroArch's output (its standard error and every log in
/// `scratch/logs`, bounded) before the scratch folder is discarded.
fn keep_output(
    dir: &Result<PathBuf, String>,
    scratch: &ScratchFolder,
    reason: &str,
    stderr: &[u8],
) -> Result<PathBuf, String> {
    let dir = dir
        .as_ref()
        .map_err(|e| format!("there is no folder for kept logs ({e})"))?;
    let name = scratch
        .folder()
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the session folder has no name")?;
    let text = format!(
        "EmuWiz Cheat Finder: RetroArch output from a failed session\nsession: {name}\n\
         reason: {reason}\n\n{}\n",
        retroarch_output_tail(&scratch.scratch(), stderr, KEPT_LOG_LINES)
    );
    let kept = kept_log::keep(dir, name, &text);
    match &kept {
        Ok(path) => log::info!("cheat finder: RetroArch output kept in {}", path.display()),
        Err(why) => log::warn!("cheat finder: RetroArch output not kept: {why}"),
    }
    kept
}

/// True when RetroArch itself was started, so it may have written output
/// worth keeping: a failed connect, or a spawn whose child was started
/// (a program that never started writes nothing, and its empty log must
/// not use up the kept-log allowance).
fn retroarch_launched(e: &FinderStartError) -> bool {
    match e {
        FinderStartError::Connect { .. } => true,
        FinderStartError::Spawn { error, .. } => error.stop.is_some(),
        _ => false,
    }
}

/// A start failure's reason for people (GUI, CLI, JSON, kept log), with
/// lines that may hold a credential redacted (best-effort).
fn start_reason(e: &FinderStartError) -> String {
    kept_log::redact_credentials(&e.to_string())
}

/// Adds the kept-log sentence (and its JSON fields) to a closing reply.
fn with_kept_log(mut reply: Reply, kept: Option<&Result<PathBuf, String>>) -> Reply {
    if let Some(kept) = kept {
        reply.text = format!("{} {}", reply.text, kept_log::notice(kept));
        if let Some(map) = reply.json.as_object_mut() {
            map.insert("notice".into(), Json::String(reply.text.clone()));
            match kept {
                Ok(path) => map.insert("kept_log".into(), json!(path.display().to_string())),
                Err(why) => map.insert("kept_log_error".into(), json!(why)),
            };
        }
    }
    reply
}

/// Where the session started, in plain words.
pub fn started_from_line(from: &[super::retroarch_stdin::session::SeededFile]) -> String {
    if from.is_empty() {
        return "Started: a new game (no save or state was copied in).".into();
    }
    let files: Vec<String> = from
        .iter()
        .map(|f| {
            format!(
                "{} (SHA-256 {}…)",
                f.source.display(),
                f.sha256.chars().take(16).collect::<String>()
            )
        })
        .collect();
    format!(
        "Started from your progress: a copy of {}. Your own files are only read; the copy \
         is discarded with the session.",
        files.join(" and ")
    )
}

/// The machine's system files from the player's own RetroArch, to be copied
/// into the session (they are only read), without those already `given`. An
/// error when the machine cannot start without any and none is there.
pub(super) fn own_system_files(
    profile: &Profile,
    config: Option<&Path>,
    home: Option<&Path>,
    given: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let Some(wanted) = super::profiles::system_files(profile.id) else {
        return Ok(Vec::new());
    };
    let is_given = |name: &str| given.iter().any(|g| g.file_name() == Some(name.as_ref()));
    let folder = config.and_then(|c| super::retroarch_stdin::session::system_folder(c, home));
    let found: Vec<PathBuf> = folder
        .iter()
        .flat_map(|f| wanted.names.iter().map(move |n| (n, f.join(n))))
        .filter(|(name, path)| !is_given(name) && path.is_file())
        .map(|(_, path)| path)
        .collect();
    if wanted.needed && found.is_empty() && !wanted.names.iter().any(|n| is_given(n)) {
        return Err(format!(
            "{} games need this computer's own system files (such as {}), and there are none in \
             RetroArch's system folder{}. Nothing was started.",
            profile.title,
            wanted.names[0],
            folder.map_or(String::new(), |f| format!(" ({})", f.display())),
        ));
    }
    Ok(found)
}

/// Why a run did not start, with what happened to its scratch folder.
#[derive(Debug, Clone, PartialEq)]
pub struct StartFailure {
    pub reason: String,
    pub closing: Option<Reply>,
    /// RetroArch's last output, only when [`FinderArgs::diagnostics`] is on.
    pub diagnostics: Option<String>,
    /// Where RetroArch's output was kept, or why it was not; `None` when
    /// RetroArch was never started (nothing to keep). Boxed to keep the
    /// error type small.
    pub kept_log: Option<Box<Result<PathBuf, String>>>,
}

impl FinderRun {
    pub fn start(args: FinderArgs) -> Result<Self, StartFailure> {
        let fail = |reason: String| StartFailure {
            reason: kept_log::redact_credentials(&reason),
            closing: None,
            diagnostics: None,
            kept_log: None,
        };
        if let Some(r) = refusal(args.profile, args.mode) {
            return Err(fail(r.to_string()));
        }
        // The player's progress is read only from local, whole storage
        // (CHRONOS's guard): nothing remote is ever read for a copy.
        if let Some(progress) = &args.progress {
            let files: Vec<&PathBuf> = match progress {
                super::retroarch_stdin::session::FinderProgress::Save(f) => f.iter().collect(),
                super::retroarch_stdin::session::FinderProgress::State(f) => vec![f],
            };
            let guard = crate::save_library::storage::Guard::default();
            for file in files {
                guard.require_whole(file).map_err(fail)?;
            }
        }
        let core = resolve_core(args.profile, &args.core).map_err(fail)?;
        let core_options = core_options(args.profile).map_err(fail)?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut firmware = args.firmware.clone();
        firmware.extend(
            own_system_files(
                args.profile,
                args.seed_config.as_deref(),
                home.as_deref(),
                &args.firmware,
            )
            .map_err(fail)?,
        );
        // A RetroArch or core that is new here is checked first, by itself.
        let builds = CheatStore::default_root()
            .ok()
            .filter(|_| args.mode == Mode::Find)
            .map(|root| VerifiedBuilds::at(&root));
        let build_note = builds.as_ref().and_then(|builds| {
            build_check::before_start(
                args.profile,
                &args.retroarch,
                &core,
                &firmware,
                &args.scratch_parent,
                &args.environment,
                builds,
            )
        });
        let scratch = ScratchFolder::create(&args.scratch_parent)
            .map_err(|e| fail(format!("scratch folder: {e}")))?;
        let launch = FinderLaunch {
            program: args.retroarch.clone(),
            program_args: Vec::new(),
            core,
            content: args.content.clone(),
            seed_config: args.seed_config.clone(),
            firmware,
            scratch: scratch.scratch(),
            environment: args.environment.clone(),
            options: stdin_options(args.profile, args.blind),
            quit_wait: FinderLaunch::DEFAULT_QUIT_WAIT,
            term_wait: FinderLaunch::DEFAULT_TERM_WAIT,
            dbus_daemon: PathBuf::from(DBUS_DAEMON),
            core_options,
            progress: args.progress.clone(),
            start_code: None,
        };
        let mut session = match FinderSession::start(launch) {
            Ok(s) => s,
            Err(e) => {
                // Read and kept before the scratch folder (and its logs) is
                // discarded. Only when RetroArch was started: before that
                // there is no output.
                let stderr = match &e {
                    FinderStartError::Connect { stderr, .. } => stderr.as_slice(),
                    _ => &[],
                };
                let diagnostics = args
                    .diagnostics
                    .then(|| retroarch_output_tail(&scratch.scratch(), stderr, OUTPUT_TAIL_LINES));
                let reason = start_reason(&e);
                let kept_log = retroarch_launched(&e)
                    .then(|| keep_output(&args.kept_logs, &scratch, &reason, stderr));
                // Discard only when nothing of the session can still be
                // running; otherwise keep the folder and say where it is.
                let discard = if start_may_still_run(&e) {
                    let folder = scratch.folder().to_path_buf();
                    log::warn!(
                        "cheat finder: scratch folder kept after a failed start, the session \
                         may still be running"
                    );
                    drop(scratch);
                    Discard::Kept {
                        folder,
                        reason: "the session may still be running".into(),
                    }
                } else {
                    scratch.discard()
                };
                return Err(StartFailure {
                    reason,
                    closing: Some(with_kept_log(
                        start_failure_closing(discard),
                        kept_log.as_ref(),
                    )),
                    diagnostics,
                    kept_log: kept_log.map(Box::new),
                });
            }
        };
        if let Some(builds) = builds {
            session.set_trust(build_check::Trust::Checked(builds));
        }
        let blind = args.blind;
        let applied = apply_profile(args.profile, session.backend());
        let mut regions = match applied {
            Ok(r) => r,
            Err(reason) => {
                let reason = kept_log::redact_credentials(&reason);
                let stop = session.stop();
                let diagnostics = args.diagnostics.then(|| {
                    retroarch_output_tail(&scratch.scratch(), &stop.stderr, OUTPUT_TAIL_LINES)
                });
                let kept = keep_output(&args.kept_logs, &scratch, &reason, &stop.stderr);
                let closing = with_kept_log(finish(&stop, scratch), Some(&kept));
                return Err(StartFailure {
                    reason,
                    closing: Some(closing),
                    diagnostics,
                    kept_log: Some(Box::new(kept)),
                });
            }
        };
        // The Spectrum 128K's other RAM banks (searched from states). Without
        // them the search still covers the memory RetroArch shows.
        let banks_note = (args.profile.id == super::write::SPECTRUM_128K
            && args.mode == Mode::Find)
            .then(|| match session.enable_banks() {
                Ok((high, hidden)) => {
                    add_banks(&mut regions, high, hidden);
                    format!(
                        "All eight RAM banks are searched. 0x4000 is bank 5, 0x8000 bank 2 and \
                         0xC000 bank {high}; the other five are listed as 0x10000 and up, and \
                         can be searched but not changed yet."
                    )
                }
                Err(why) => format!(
                    "Only the three RAM banks RetroArch shows are searched: {}.",
                    kept_log::redact_credentials(&why)
                ),
            });
        let backend = session.backend();
        let report = backend.report().clone();
        let witness = backend.witness();
        let count = MemoryBackend::frame_count(backend).ok().flatten();
        let frames = frames_reply(count, Some(witness), blind);
        let mut started = describe(args.profile, &regions, &report, frames);
        if let Some(note) = banks_note {
            let _ = write!(started.text, "\nNote: {note}");
            if let Some(map) = started.json.as_object_mut() {
                map.insert("banks".into(), json!(note));
            }
        }
        if let Some(note) = build_note {
            let _ = write!(started.text, "\nNote: {note}");
            if let Some(map) = started.json.as_object_mut() {
                map.insert("build_check".into(), json!(note));
            }
        }
        let mut search = Search::new(args.profile, report.identity.clone(), blind);
        // W2: bind writing (Fuse 48K find sessions only; reads only).
        let session_id = scratch
            .folder()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // The game's identity for saved cheats is read from the session's
        // own copy of the game, never the library file.
        let copy = scratch
            .scratch()
            .join("content")
            .join(args.content.file_name().unwrap_or_default());
        let workshop = if args.mode == Mode::Find {
            Workshop::start(
                &mut session,
                args.profile.id,
                session_id,
                copy,
                args.kept_logs.clone(),
                CheatStore::default_root(),
            )
        } else {
            Workshop::start(
                &mut session,
                "probe-only",
                session_id,
                copy,
                args.kept_logs.clone(),
                Err("a probe never changes values".into()),
            )
        };
        started.text = format!("{}\n{}", started.text, workshop.availability_line());
        if let Some(map) = started.json.as_object_mut() {
            map.insert("writing".into(), workshop.availability());
        }
        if workshop.availability()["available"] == true {
            let spans = match session.backend().ram_map() {
                Some(map) => vec![map.binding().proved_span()],
                None => super::write::write_allowlist(args.profile.id).to_vec(),
            };
            if let Some(words) = read_only_part(&regions, &spans) {
                let _ = write!(started.text, "\n{words}");
                if let Some(map) = started.json.as_object_mut() {
                    map.insert("read_only_part".into(), json!(words));
                }
            }
            search.changeable = Some(spans);
        }
        // Evidence only, never part of a cheat's key (CALIBURN 2026-12-02).
        let from = session.started_from();
        started.text = format!("{}\n{}", started.text, started_from_line(from));
        if let Some(map) = started.json.as_object_mut() {
            map.insert(
                "started_from".into(),
                json!(
                    from.iter()
                        .map(|f| json!({"source": f.source.display().to_string(),
                                    "sha256": f.sha256, "bytes": f.bytes}))
                        .collect::<Vec<_>>()
                ),
            );
        }
        Ok(Self {
            session,
            scratch,
            regions,
            search,
            started,
            kept_logs: args.kept_logs.clone(),
            workshop,
        })
    }

    pub fn run(&mut self, cmd: &Command) -> Result<Reply, String> {
        if Workshop::is_workshop(cmd) {
            return self.workshop.run(&mut self.session, cmd);
        }
        let mut b = ProfiledBackend::new(self.session.backend(), &self.regions);
        self.search.run(&mut b, cmd)
    }

    /// W3: how long the driver may wait for input before the next freeze
    /// tick is due; `None` when nothing is held.
    pub fn tick_due(&self) -> Option<std::time::Duration> {
        self.workshop.tick_due()
    }

    /// W3: one freeze tick if due, between commands on the driver's own
    /// thread (so never two batches at once). A reply only when holding
    /// stopped.
    pub fn tick(&mut self) -> Option<Reply> {
        self.workshop.tick(&mut self.session)
    }

    /// The folders this run owns while it runs (its session folder and its
    /// private bus folder), so a leftover report never lists them.
    pub fn owned_paths(&self) -> Vec<PathBuf> {
        let mut owned = vec![self.scratch.folder().to_path_buf()];
        owned.extend(self.session.bus_folder().map(Path::to_path_buf));
        owned
    }

    /// True once RetroArch has exited by itself (for example, the game
    /// window was closed). Only reads its exit status; nothing is sent.
    pub fn child_exited(&mut self) -> bool {
        self.session.child_exited()
    }

    /// Stops RetroArch and its bus, then discards scratch if both stopped.
    /// Unless RetroArch closed cleanly (exit code 0), its output is kept
    /// first ([`kept_log`]).
    pub fn close(mut self) -> Reply {
        // Release every hold before the normal close; nothing is written
        // back (owner 2026-12-02): the session is disposable, and progress
        // made after a cheat is never undone automatically.
        let restored = self.workshop.release_at_close(&mut self.session);
        let stop = self.session.stop();
        let clean = stop.retroarch.notice() == CLOSED_NOTICE;
        let kept = (!clean).then(|| {
            keep_output(
                &self.kept_logs,
                &self.scratch,
                &stop.retroarch.describe(),
                &stop.stderr,
            )
        });
        let mut reply = with_kept_log(finish(&stop, self.scratch), kept.as_ref());
        if let Some(r) = restored {
            reply.text = format!("{r} {}", reply.text);
            if let Some(map) = reply.json.as_object_mut() {
                map.insert("restored".into(), json!(r));
            }
        }
        reply
    }
}

/// How long `probe` lets the game run before describing frame counting.
pub const PROBE_SETTLE: Duration = Duration::from_millis(500);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cheat_finder::profiles::by_id;
    use crate::cheat_finder::script::parse_script;
    use archivefs_memscan::testing::{FakeBackend, FrameCounter};
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    /// Live 2026-12-13: an MSX game stayed black, because the session's
    /// system folder was empty.
    #[test]
    fn a_machine_gets_its_system_files_from_the_players_retroarch() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("retroarch.cfg");
        let beside = dir.path().join("system");
        let named = dir.path().join("bios");
        for d in [&beside, &named] {
            std::fs::create_dir(d).unwrap();
        }
        std::fs::write(&config, "video_driver = \"gl\"\n").unwrap();
        let msx = by_id("msx-fmsx").unwrap();
        let of = |p, given: &[PathBuf]| own_system_files(p, Some(&config), None, given);
        let why = of(msx, &[]).unwrap_err();
        assert!(
            why.contains("MSX.ROM") && why.contains("Nothing was started"),
            "{why}"
        );
        assert!(
            of(by_id("atari-8bit-atari800").unwrap(), &[])
                .unwrap()
                .is_empty()
        );
        assert!(
            of(by_id("commodore-64-vice-x64sc").unwrap(), &[])
                .unwrap()
                .is_empty()
        );
        std::fs::write(beside.join("MSX.ROM"), b"a").unwrap();
        std::fs::write(beside.join("OTHER.ROM"), b"a").unwrap();
        assert_eq!(of(msx, &[]).unwrap(), [beside.join("MSX.ROM")]);
        // One given by hand is not copied twice.
        assert!(of(msx, &["/x/MSX.ROM".into()]).unwrap().is_empty());
        // The folder the settings name comes first.
        std::fs::write(
            &config,
            format!("system_directory = \"{}\"\n", named.display()),
        )
        .unwrap();
        std::fs::write(named.join("MSX2.ROM"), b"a").unwrap();
        assert_eq!(of(msx, &[]).unwrap(), [named.join("MSX2.ROM")]);
    }

    #[test]
    fn a_failed_start_keeps_the_folder_unless_retroarch_and_the_bus_are_both_stopped() {
        let gone = || StopOutcome::AlreadyExited(ExitStatus::from_raw(0));
        let running = || StopOutcome::StillRunning { pid: 1 };
        let spawn = |bus| FinderStartError::Spawn {
            error: super::super::retroarch_stdin::SpawnError {
                error: std::io::Error::other("no such file"),
                stop: None,
            },
            bus,
        };
        // RetroArch was started, then its start failed and it was stopped.
        let started = |stop, bus| FinderStartError::Spawn {
            error: super::super::retroarch_stdin::SpawnError {
                error: std::io::Error::other("no reader thread"),
                stop: Some(stop),
            },
            bus,
        };
        assert!(!start_may_still_run(&spawn(gone())));
        assert!(start_may_still_run(&spawn(running())));
        assert!(start_may_still_run(&spawn(StopOutcome::Failed(
            "wait".into()
        ))));
        assert!(!start_may_still_run(&started(gone(), gone())));
        assert!(start_may_still_run(&started(running(), gone())));
        assert!(start_may_still_run(&started(
            StopOutcome::Failed("wait".into()),
            gone()
        )));
        assert!(start_may_still_run(&started(gone(), running())));
        let connect = |stop, bus| FinderStartError::Connect {
            error: archivefs_memscan::BackendError::Timeout,
            stop,
            stderr: Vec::new(),
            bus,
        };
        assert!(!start_may_still_run(&connect(gone(), gone())));
        assert!(start_may_still_run(&connect(gone(), running())));
        assert!(start_may_still_run(&connect(running(), gone())));
        assert!(start_may_still_run(&connect(
            gone(),
            StopOutcome::Failed("wait".into())
        )));
        assert!(start_may_still_run(&connect(
            StopOutcome::Failed("wait".into()),
            gone()
        )));
        assert!(start_may_still_run(&FinderStartError::Bus("x".into())));
        assert!(!start_may_still_run(&FinderStartError::Config("x".into())));
    }

    #[test]
    fn a_failed_start_says_removed_only_when_the_folder_is_gone() {
        let removed = start_failure_closing(Discard::Removed {
            files: 1,
            dirs: 1,
            links: 0,
            bytes: 1,
        });
        assert_eq!(removed.json["scratch_removed"], true);
        let kept = start_failure_closing(Discard::Kept {
            folder: PathBuf::from("/s/session-1"),
            reason: "the session may still be running".into(),
        });
        assert_eq!(kept.json["scratch_removed"], false);
        assert!(kept.text.contains("kept in /s/session-1"), "{}", kept.text);
        let partly = start_failure_closing(Discard::PartlyRemoved {
            folder: PathBuf::from("/s/session-2"),
            reason: "a file could not be removed".into(),
            remaining: None,
        });
        assert_eq!(partly.json["scratch_removed"], false);
        assert!(partly.text.contains("/s/session-2"), "{}", partly.text);
    }

    fn spectrum_fake() -> FakeBackend {
        let mut ram = vec![0u8; 0x1_0000];
        ram[..4].copy_from_slice(&[0xF3, 0xAF, 0x11, 0xFF]);
        FakeBackend::new(ContentIdentity {
            content_name: "frogger".into(),
            content_crc32: Some(1),
        })
        .with_region(Region::unknown(RegionId(0), 0, 0x1_0000), ram)
        .with_counter(FrameCounter {
            address: 0x5C78,
            width: 2,
            order: ByteOrder::Little,
        })
        .with_frame_basis(FrameBasis::CountedVerified)
    }

    fn run_script(profile: &'static Profile, fake: &mut FakeBackend, script: &str) -> Vec<Reply> {
        let regions = apply_profile(profile, fake).unwrap();
        let identity = fake.identity().unwrap();
        let mut b = ProfiledBackend::new(fake, &regions);
        let mut search = Search::new(profile, identity, false);
        parse_script(script)
            .unwrap()
            .iter()
            .map(|(_, c)| search.run(&mut b, c).unwrap())
            .collect()
    }

    #[test]
    fn the_spectrum_profile_labels_the_map() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let regions = apply_profile(p, &mut spectrum_fake()).unwrap();
        assert_eq!(regions.len(), 3);
        assert_eq!(regions[0].kind.value, MemoryKind::Rom);
        assert!(!searched(&regions[0]), "ROM is not searched");
        assert_eq!(regions[2].domain.value, MemoryDomain::SystemRam);
        assert_eq!(regions[2].domain.provenance, Provenance::VerifiedProfile);
        assert_eq!(regions[2].byte_order.value, ByteOrder::Little);
    }

    #[test]
    fn a_profile_that_does_not_match_is_refused() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let mut fake = spectrum_fake();
        fake.set_bytes(0, &[0, 0, 0, 0]);
        let e = apply_profile(p, &mut fake).unwrap_err();
        assert!(e.contains("does not match"), "{e}");
        let mut short = FakeBackend::new(ContentIdentity {
            content_name: "x".into(),
            content_crc32: None,
        })
        .with_region(Region::unknown(RegionId(0), 0, 0x8000), vec![0; 0x8000]);
        let e = apply_profile(p, &mut short).unwrap_err();
        assert!(e.contains("does not look like"), "{e}");
    }

    #[test]
    fn optional_cart_ram_is_labelled_only_when_present() {
        let g = by_id("game-boy-gambatte").unwrap();
        let mut rom = vec![0u8; 0xE000];
        rom[0x104..0x108].copy_from_slice(&[0xCE, 0xED, 0x66, 0x66]);
        let id = ContentIdentity {
            content_name: "power pro".into(),
            content_crc32: None,
        };
        let mut with_ram = FakeBackend::new(id.clone())
            .with_region(Region::unknown(RegionId(0), 0, 0xE000), rom.clone());
        let regions = apply_profile(g, &mut with_ram).unwrap();
        let ram = regions.iter().find(|r| r.start == 0xA000).unwrap();
        assert_eq!(ram.domain.value, MemoryDomain::CartRam);
        assert!(!bank_known(ram));
        let mut without = FakeBackend::new(id)
            .with_region(
                Region::unknown(RegionId(0), 0, 0xA000),
                rom[..0xA000].to_vec(),
            )
            .with_region(
                Region::unknown(RegionId(1), 0xC000, 0x2000),
                vec![0; 0x2000],
            );
        let regions = apply_profile(g, &mut without).unwrap();
        assert!(regions.iter().all(|r| r.start != 0xA000));
    }

    #[test]
    fn the_gate_4a_script_finds_only_frames_and_says_so_plainly() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let script = "start u16 unknown\n\
                      step 1\nincreased-by 1\nstep 1\nincreased-by 1\n\
                      step 1\nincreased-by 1\nstep 1\nincreased-by 1\n\
                      same\nstep 3\nincreased-by 3\nlist\n";
        let replies = run_script(p, &mut spectrum_fake(), script);
        let last_scan = &replies[replies.len() - 2];
        assert_eq!(last_scan.json["survivors"], 1);
        assert_eq!(last_scan.json["candidates"][0]["address"], "0x5c78");
        assert_eq!(last_scan.json["bank_known"], true);
        assert_eq!(last_scan.json["stage"], "address_discovered");
        assert!(last_scan.json.get("exportable").is_none());
        let t = &last_scan.text;
        assert!(
            t.contains("It's the only place that matched what you did."),
            "{t}"
        );
        assert!(t.contains("not a cheat"), "{t}");
        for word in ["lives", "counter", "health", "score"] {
            assert!(!t.to_lowercase().contains(word), "names the value: {t}");
        }
    }

    #[test]
    fn a_multi_byte_search_with_unknown_byte_order_asks_for_one() {
        let g = by_id("game-boy-gambatte").unwrap();
        let mut rom = vec![0u8; 0xA000];
        rom[0x104..0x108].copy_from_slice(&[0xCE, 0xED, 0x66, 0x66]);
        let mut fake = FakeBackend::new(ContentIdentity {
            content_name: "sml".into(),
            content_crc32: None,
        })
        .with_region(Region::unknown(RegionId(0), 0, 0xA000), rom)
        .with_region(
            Region::unknown(RegionId(1), 0xC000, 0x2000),
            vec![0; 0x2000],
        );
        let regions = apply_profile(g, &mut fake).unwrap();
        let identity = fake.identity().unwrap();
        let mut b = ProfiledBackend::new(&mut fake, &regions);
        let mut s = Search::new(g, identity, false);
        let start = Command::Start {
            ty: ValueType::U16,
            start: Start::Unknown,
        };
        let e = s.run(&mut b, &start).unwrap_err();
        assert!(e.contains("order little"), "{e}");
        s.run(&mut b, &Command::Order(ByteOrder::Little)).unwrap();
        assert!(s.run(&mut b, &start).is_ok());
        assert!(
            s.run(
                &mut b,
                &Command::Start {
                    ty: ValueType::U8,
                    start: Start::Unknown
                }
            )
            .is_ok()
        );
    }

    #[test]
    fn each_place_says_whether_it_can_be_changed_or_only_read() {
        let (p, mut fake, mut search) = lives_search();
        let first = step_on(&mut search, p, &mut fake, "start u8 exact 3").unwrap();
        // Not known: nothing is claimed.
        assert!(first.json["candidates"][0]["can_change"].is_null());
        assert!(!first.text.contains("can only be read"), "{}", first.text);
        search.changeable = Some(vec![Span {
            start: 0x8001,
            end: 0xC000,
        }]);
        let marked = step_on(&mut search, p, &mut fake, "exact 3").unwrap();
        assert_eq!(marked.json["candidates"][0]["can_change"], false);
        assert_eq!(marked.json["candidates"][1]["can_change"], true);
        assert!(marked.text.contains("can only be read"), "{}", marked.text);
        assert!(marked.text.contains("can be changed"), "{}", marked.text);
        // The amounts for the whole search, and nothing when all can change.
        let region = |id, start, len| {
            let mut r = Region::unknown(RegionId(id), start, len);
            r.kind = Attr::new(MemoryKind::Ram, Provenance::VerifiedProfile);
            r
        };
        let regions = [region(0, 0x4000, 0xC000), region(1, 0x1_0000, 0x1_4000)];
        let shown = [Span {
            start: 0x4000,
            end: 0x1_0000,
        }];
        let words = read_only_part(&regions, &shown).unwrap();
        assert!(
            words.contains("48 KiB can be changed and 80 KiB can only be read"),
            "{words}"
        );
        assert_eq!(read_only_part(&regions[..1], &shown), None);
    }

    #[test]
    fn blind_options_use_no_frame_counter() {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let normal = stdin_options(p, false);
        assert!(normal.frame_witness.is_some() && normal.witness_search.is_some());
        let blind = stdin_options(p, true);
        assert!(blind.frame_witness.is_none() && blind.witness_search.is_none());
        let r = frames_reply(None, None, true);
        assert!(r.text.contains("not checked (blind run"), "{}", r.text);
        assert_eq!(r.json["blind"], true);
    }

    /// Runs one command on `fake` as it is now (the test changes memory
    /// between commands, as the game would).
    fn step_on(
        search: &mut Search,
        profile: &'static Profile,
        fake: &mut FakeBackend,
        line: &str,
    ) -> Result<Reply, String> {
        let regions = apply_profile(profile, fake).unwrap();
        let mut b = ProfiledBackend::new(fake, &regions);
        // One line at a time, as the CLI reads them; these searches are u8.
        let cmd = crate::cheat_finder::script::parse_line(line, Some(ValueType::U8))
            .unwrap()
            .unwrap();
        search.run(&mut b, &cmd)
    }

    fn lives_search() -> (&'static Profile, FakeBackend, Search) {
        let p = by_id("spectrum-48k-fuse").unwrap();
        let mut fake = spectrum_fake();
        fake.set_bytes(0x8000, &[3, 3]);
        let identity = fake.identity().unwrap();
        (p, fake, Search::new(p, identity, false))
    }

    #[test]
    fn each_round_is_recorded_and_a_drop_of_exactly_one_is_marked() {
        let (p, mut fake, mut s) = lives_search();
        let start = step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        assert_eq!(start.json["round"], 0);
        assert_eq!(start.json["rounds"][0]["survivors"], 0xC000);
        assert_eq!(start.json["undo_available"], false);
        fake.set_bytes(0x8000, &[2, 1]);
        step_on(&mut s, p, &mut fake, "decreased").unwrap();
        fake.set_bytes(0x8000, &[1, 0]);
        step_on(&mut s, p, &mut fake, "decreased").unwrap();
        let list = step_on(&mut s, p, &mut fake, "list 1000").unwrap();
        assert_eq!(list.json["survivors"], 2);
        assert_eq!(list.json["round"], 2);
        let rounds: Vec<_> = list.json["rounds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["command"].as_str().unwrap().to_string(),
                    r["survivors"].clone(),
                )
            })
            .collect();
        assert_eq!(
            rounds,
            [
                ("start u8 unknown".to_string(), json!(0xC000)),
                ("decreased".to_string(), json!(2)),
                ("decreased".to_string(), json!(2)),
            ]
        );
        let lives = &list.json["candidates"][0];
        assert_eq!(lives["address"], "0x8000");
        assert_eq!(lives["history"], json!([3, 2, 1]));
        assert_eq!(lives["down_by_one_each_time"], true);
        let other = &list.json["candidates"][1];
        assert_eq!(other["history"], json!([3, 1, 0]));
        assert_eq!(other["down_by_one_each_time"], false);
        assert!(
            list.text
                .contains("each round 3 -> 2 -> 1 (went down by exactly 1 each time)"),
            "{}",
            list.text
        );
        assert!(
            list.text.contains("each round 3 -> 1 -> 0"),
            "{}",
            list.text
        );
        assert!(!list.text.contains("3 -> 1 -> 0 (went"), "{}", list.text);
    }

    #[test]
    fn decreased_by_one_keeps_only_a_drop_of_exactly_one() {
        let (p, mut fake, mut s) = lives_search();
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        fake.set_bytes(0x8000, &[2, 1]);
        let r = step_on(&mut s, p, &mut fake, "decreased-by 1").unwrap();
        assert_eq!(r.json["survivors"], 1);
        assert_eq!(r.json["candidates"][0]["address"], "0x8000");
        assert_eq!(r.json["candidates"][0]["down_by_one_each_time"], true);
    }

    #[test]
    fn undo_takes_back_one_answer_and_compares_from_the_check_before_it() {
        let (p, mut fake, mut s) = lives_search();
        assert!(
            step_on(&mut s, p, &mut fake, "undo")
                .unwrap_err()
                .contains("start")
        );
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        assert!(
            step_on(&mut s, p, &mut fake, "undo")
                .unwrap_err()
                .contains("Nothing to take back")
        );
        fake.set_bytes(0x8000, &[2, 3]);
        // A wrong answer: the lives went down, but "same" is given.
        let wrong = step_on(&mut s, p, &mut fake, "same").unwrap();
        let wrong_left = wrong.json["survivors"].as_u64().unwrap();
        assert_eq!(wrong_left, 0xC000 - 1);
        assert_eq!(wrong.json["undo_available"], true);
        let undo = step_on(&mut s, p, &mut fake, "undo").unwrap();
        assert_eq!(undo.json["event"], "undo");
        assert_eq!(undo.json["undone"], "same");
        assert_eq!(undo.json["survivors"], 0xC000);
        assert_eq!(undo.json["round"], 0);
        assert_eq!(undo.json["undo_available"], false);
        assert!(
            undo.text.starts_with("Took back your last answer (same)."),
            "{}",
            undo.text
        );
        // Only once.
        assert!(
            step_on(&mut s, p, &mut fake, "undo")
                .unwrap_err()
                .contains("Nothing to take back")
        );
        // The next answer compares with the start (3), not the undone check.
        fake.set_bytes(0x8000, &[1, 3]);
        let next = step_on(&mut s, p, &mut fake, "decreased-by 2").unwrap();
        assert_eq!(next.json["survivors"], 1);
        assert_eq!(next.json["candidates"][0]["address"], "0x8000");
        assert_eq!(next.json["candidates"][0]["history"], json!([3, 1]));
        assert_eq!(next.json["rounds"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn undo_after_two_answers_takes_back_only_the_second() {
        let (p, mut fake, mut s) = lives_search();
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        fake.set_bytes(0x8000, &[2, 1]);
        let first = step_on(&mut s, p, &mut fake, "decreased").unwrap();
        fake.set_bytes(0x8000, &[1, 0]);
        step_on(&mut s, p, &mut fake, "decreased-by 1").unwrap();
        let undo = step_on(&mut s, p, &mut fake, "undo").unwrap();
        assert_eq!(undo.json["undone"], "decreased-by 1");
        assert_eq!(undo.json["round"], 1);
        assert_eq!(undo.json["survivors"], first.json["survivors"]);
        assert_eq!(undo.json["undo_available"], false);
        let rounds: Vec<_> = undo.json["rounds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["command"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(rounds, ["start u8 unknown", "decreased"]);
        // "now" and "was" are the first answer's check and the start, two
        // levels back, exactly as they were before the second answer.
        let lives = &undo.json["candidates"][0];
        assert_eq!(lives["address"], "0x8000");
        assert_eq!(lives["value"], 2);
        assert_eq!(lives["previous"], 3);
        assert_eq!(lives["history"], json!([3, 2]));
        assert_eq!(lives, &first.json["candidates"][0]);
    }

    #[test]
    fn a_new_start_cannot_be_undone_into_the_old_search() {
        let (p, mut fake, mut s) = lives_search();
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        fake.set_bytes(0x8000, &[2, 1]);
        step_on(&mut s, p, &mut fake, "decreased").unwrap();
        let again = step_on(&mut s, p, &mut fake, "start u8 exact 2").unwrap();
        assert_eq!(again.json["undo_available"], false);
        assert!(
            step_on(&mut s, p, &mut fake, "undo")
                .unwrap_err()
                .contains("Nothing to take back")
        );
        let list = step_on(&mut s, p, &mut fake, "list 1000").unwrap();
        assert_eq!(list.json["rounds"].as_array().unwrap().len(), 1);
        assert_eq!(list.json["rounds"][0]["command"], "start u8 exact 2");
        let lives = &list.json["candidates"][0];
        assert_eq!(lives["address"], "0x8000");
        assert_eq!(lives["value"], 2);
        assert!(lives["previous"].is_null());
        assert_eq!(lives["history"], json!([2]));
    }

    /// Snapshot bytes the whole search holds, each shared snapshot once.
    fn held_snapshot_bytes(s: &Search) -> u64 {
        let mut seen: Vec<*const Snapshot> = Vec::new();
        let all = s
            .rounds
            .iter()
            .filter_map(|r| r.snapshot.as_ref())
            .chain(s.last.as_ref())
            .chain(s.previous.as_ref())
            .chain(s.undo.as_ref().and_then(|u| u.previous.as_ref()));
        let mut bytes = 0;
        for snap in all {
            if !seen.contains(&Arc::as_ptr(snap)) {
                seen.push(Arc::as_ptr(snap));
                bytes += snap.total_bytes();
            }
        }
        bytes
    }

    #[test]
    fn the_worst_case_of_largest_snapshots_stays_within_the_byte_limit() {
        // The real worst case is 64 MiB snapshots (memscan's largest)
        // against 256 MiB: exactly four. The rule depends only on that
        // ratio, so it is proved here at the same ratio with this fake's
        // 48 KiB snapshots instead of allocating 320 MiB in a test.
        assert_eq!(
            KEPT_ROUND_SNAPSHOT_BYTES,
            4 * archivefs_memscan::DEFAULT_SNAPSHOT_LIMIT
        );
        let (p, mut fake, mut s) = lives_search();
        let size = 0xC000;
        s.round_bytes_limit = 4 * size;
        fake.set_bytes(0x8000, &[200]);
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        assert_eq!(s.last.as_ref().unwrap().total_bytes(), size);
        let mut value = 200u8;
        for step in 0..12 {
            value -= 1;
            fake.set_bytes(0x8000, &[value]);
            let line = if step == 5 { "undo" } else { "decreased" };
            step_on(&mut s, p, &mut fake, line).unwrap();
            let kept = s.rounds.iter().filter(|r| r.snapshot.is_some()).count();
            assert!(kept <= 4, "{kept} kept after step {step}");
            let held = held_snapshot_bytes(&s);
            assert!(held <= 4 * size, "{held} bytes held after step {step}");
            // All three saved snapshots are the newest three rounds' own,
            // shared, never copies: last is the newest round's, previous
            // the one before, and the undo point's the one before that.
            let n = s.rounds.len();
            let round = |back: usize| {
                s.rounds[n - 1 - back]
                    .snapshot
                    .as_ref()
                    .unwrap_or_else(|| panic!("round {} lost its snapshot", n - 1 - back))
            };
            assert!(
                Arc::ptr_eq(s.last.as_ref().unwrap(), round(0)),
                "last, step {step}"
            );
            let previous = s.previous.as_ref().expect("previous after an answer");
            assert!(Arc::ptr_eq(previous, round(1)), "previous, step {step}");
            match s.undo.as_ref() {
                Some(undo) => match undo.previous.as_ref() {
                    Some(back) => assert!(Arc::ptr_eq(back, round(2)), "undo, step {step}"),
                    // Only the first answer's undo point has nothing before.
                    None => assert_eq!(n, 2, "step {step}"),
                },
                // Undo was used at step 5 and nothing since.
                None => assert_eq!(step, 5),
            }
        }
        // A new start drops everything from the old search.
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        assert_eq!(held_snapshot_bytes(&s), size);
    }

    #[test]
    fn only_a_bounded_number_of_round_snapshots_is_kept() {
        let (p, mut fake, mut s) = lives_search();
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        for _ in 0..KEPT_ROUND_SNAPSHOTS + 5 {
            step_on(&mut s, p, &mut fake, "same").unwrap();
        }
        assert_eq!(s.rounds.len(), KEPT_ROUND_SNAPSHOTS + 6);
        let kept = s.rounds.iter().filter(|r| r.snapshot.is_some()).count();
        assert_eq!(kept, KEPT_ROUND_SNAPSHOTS);
        assert!(s.rounds[0].snapshot.is_none() && s.rounds.last().unwrap().snapshot.is_some());
        let list = step_on(&mut s, p, &mut fake, "list 1").unwrap();
        let history = list.json["candidates"][0]["history"]
            .as_array()
            .unwrap()
            .clone();
        assert!(history[0].is_null() && !history.last().unwrap().is_null());
    }

    #[test]
    fn round_snapshots_are_bounded_by_total_bytes_too() {
        let (p, mut fake, mut s) = lives_search();
        // The fake's searched map is 48 KiB per snapshot: room for two.
        s.round_bytes_limit = 100 * 1024;
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        for v in [2u8, 1] {
            fake.set_bytes(0x8000, &[v]);
            step_on(&mut s, p, &mut fake, "decreased").unwrap();
        }
        let kept: Vec<bool> = s.rounds.iter().map(|r| r.snapshot.is_some()).collect();
        assert_eq!(kept, [false, true, true]);
        let bytes: u64 = s
            .rounds
            .iter()
            .filter_map(|r| r.snapshot.as_ref())
            .map(|x| x.total_bytes())
            .sum();
        assert!(bytes <= 100 * 1024, "{bytes}");
        let list = step_on(&mut s, p, &mut fake, "list 1").unwrap();
        assert_eq!(list.json["candidates"][0]["address"], "0x8000");
        assert_eq!(list.json["candidates"][0]["history"], json!([null, 2, 1]));
        // Unknown values never count as "down by exactly 1 each time".
        assert_eq!(list.json["candidates"][0]["down_by_one_each_time"], false);
    }

    #[test]
    fn a_snapshot_bigger_than_the_byte_limit_is_not_kept_and_the_search_still_works() {
        let (p, mut fake, mut s) = lives_search();
        s.round_bytes_limit = 16 * 1024;
        step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        fake.set_bytes(0x8000, &[2]);
        let r = step_on(&mut s, p, &mut fake, "decreased").unwrap();
        assert!(s.rounds.iter().all(|r| r.snapshot.is_none()));
        assert_eq!(r.json["survivors"], 1);
        assert_eq!(r.json["candidates"][0]["value"], 2);
        assert_eq!(r.json["candidates"][0]["previous"], 3);
        assert_eq!(r.json["candidates"][0]["history"], json!([null, null]));
        assert_eq!(r.json["rounds"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn value_history_is_given_only_for_the_places_shown() {
        let (p, mut fake, mut s) = lives_search();
        let start = step_on(&mut s, p, &mut fake, "start u8 unknown").unwrap();
        assert_eq!(start.json["survivors"], 0xC000);
        assert_eq!(start.json["candidates"].as_array().unwrap().len(), 5);
        assert_eq!(start.json.to_string().matches("\"history\"").count(), 5);
        let same = step_on(&mut s, p, &mut fake, "same").unwrap();
        assert_eq!(same.json.to_string().matches("\"history\"").count(), 5);
        let list = step_on(&mut s, p, &mut fake, "list 3").unwrap();
        assert_eq!(list.json.to_string().matches("\"history\"").count(), 3);
        // The round list carries counts only, no values.
        for round in list.json["rounds"].as_array().unwrap() {
            let mut keys: Vec<_> = round.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, ["command", "round", "survivors"]);
        }
    }

    #[test]
    fn a_profile_is_refused_for_any_other_core() {
        let spectrum = by_id("spectrum-48k-fuse").unwrap();
        let lib = "/usr/lib/x86_64-linux-gnu/libretro";
        assert!(core_refusal(spectrum, Path::new(&format!("{lib}/fuse_libretro.so"))).is_none());
        for other in [
            format!("{lib}/gambatte_libretro.so"),
            "ZX Spectrum".to_string(),
            String::new(),
        ] {
            let r = core_refusal(spectrum, Path::new(&other)).unwrap();
            assert!(
                r.contains("fuse_libretro") && r.contains("Nothing was started"),
                "{r}"
            );
        }
        // FinderRun::start refuses it before any scratch folder is made.
        let parent = tempfile::tempdir().unwrap();
        let err = FinderRun::start(FinderArgs {
            profile: spectrum,
            mode: Mode::Find,
            retroarch: PathBuf::from("/nonexistent/retroarch"),
            core: PathBuf::from(format!("{lib}/gambatte_libretro.so")),
            content: PathBuf::from("/nonexistent/game.z80"),
            seed_config: None,
            firmware: Vec::new(),
            scratch_parent: parent.path().to_path_buf(),
            environment: FinderEnvironment {
                display: None,
                xauthority: None,
                wayland_display: None,
                xdg_runtime_dir: None,
                path: "/usr/bin".into(),
            },
            blind: false,
            diagnostics: false,
            kept_logs: Err("not used by this test".into()),
            progress: None,
        })
        .err()
        .unwrap();
        assert!(
            err.reason.contains("gambatte_libretro.so"),
            "{}",
            err.reason
        );
        assert!(err.closing.is_none());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn refusals_come_before_anything_starts() {
        let amiga = by_id("amiga-puae").unwrap();
        assert!(refusal(amiga, Mode::Probe).is_none());
        assert!(refusal(amiga, Mode::Find).unwrap().contains("Amiga"));
        let st = by_id("atari-st-hatari").unwrap();
        assert!(refusal(st, Mode::Probe).is_some());
        assert!(refusal(by_id("spectrum-48k-fuse").unwrap(), Mode::Find).is_none());
    }

    #[test]
    fn mgba_may_be_probed_but_never_searched() {
        let mgba = by_id("game-boy-mgba").unwrap();
        assert!(mgba.not_working_yet);
        assert_eq!(mgba.status_label(), "not working yet");
        assert!(refusal(mgba, Mode::Probe).is_none());
        let r = refusal(mgba, Mode::Find).unwrap();
        assert!(r.contains("not working with the finder yet"), "{r}");
        // Gambatte is named for original Game Boy games only.
        assert!(
            r.contains("For an original Game Boy game, the gambatte core"),
            "{r}"
        );
        assert!(r.contains("Game Boy Color games are not supported"), "{r}");
    }

    #[test]
    fn every_profile_core_option_passes_the_allowlist() {
        for p in crate::cheat_finder::profiles::PROFILES {
            assert!(core_options(p).is_ok(), "{}", p.id);
        }
        // W7: the gambatte profile always pins original Game Boy hardware.
        let gb = by_id("game-boy-gambatte").unwrap();
        assert_eq!(
            core_options(gb).unwrap(),
            [CoreOption::from_pair("gambatte_gb_hwmode", "GB").unwrap()]
        );
    }

    #[test]
    fn output_tail_reads_only_the_last_lines_of_real_log_files() {
        let root = tempfile::tempdir().unwrap();
        let logs = root.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        let text: String = (1..=100).map(|i| format!("line {i}\n")).collect();
        std::fs::write(logs.join("retroarch.log"), text).unwrap();
        let outside = root.path().join("outside.log");
        std::fs::write(&outside, "SECRET outside the logs folder\n").unwrap();
        std::os::unix::fs::symlink(&outside, logs.join("linked.log")).unwrap();
        let t = retroarch_output_tail(root.path(), b"\nfirst\n\nlast error\n", 3);
        assert!(
            t.contains("standard error") && t.contains("first\nlast error"),
            "{t}"
        );
        assert!(t.contains("line 98\nline 99\nline 100"), "{t}");
        assert!(!t.contains("line 97"), "{t}");
        assert!(!t.contains("SECRET"), "a link is never followed: {t}");
        let empty = tempfile::tempdir().unwrap();
        assert!(retroarch_output_tail(empty.path(), b"", 3).contains("no output"));
    }

    #[test]
    fn output_tail_reads_a_bounded_number_of_files_and_hides_credentials() {
        let scratch = tempfile::tempdir().unwrap();
        let logs = scratch.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        for i in 0..OUTPUT_TAIL_FILES + 3 {
            std::fs::write(logs.join(format!("log{i:02}.log")), format!("file {i}\n")).unwrap();
        }
        let t = retroarch_output_tail(scratch.path(), b"user token=abc123\n", 3);
        assert!(t.contains("3 more log files were not read"), "{t}");
        assert_eq!(
            t.matches("--- RetroArch log ").count(),
            OUTPUT_TAIL_FILES,
            "{t}"
        );
        assert!(
            !t.contains("abc123") && t.contains(kept_log::REDACTED_LINE),
            "{t}"
        );
    }

    #[test]
    fn output_tail_still_reads_a_real_file_in_a_normal_logs_folder() {
        let scratch = tempfile::tempdir().unwrap();
        let logs = scratch.path().join("logs");
        std::fs::create_dir(&logs).unwrap();
        std::fs::write(logs.join("retroarch.log"), "core loaded\nunloaded\n").unwrap();
        let t = retroarch_output_tail(scratch.path(), b"", 3);
        assert!(t.contains("RetroArch log retroarch.log"), "{t}");
        assert!(t.contains("core loaded\nunloaded"), "{t}");
        assert!(!t.contains("no output"), "{t}");
    }

    #[test]
    fn output_tail_never_follows_a_logs_folder_replaced_by_a_link() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("id_key"), "SECRET outside scratch\n").unwrap();
        let scratch = root.path().join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        std::os::unix::fs::symlink(&outside, scratch.join("logs")).unwrap();
        let t = retroarch_output_tail(&scratch, b"", 3);
        assert!(!t.contains("SECRET") && !t.contains("id_key"), "{t}");
        assert!(t.contains("no output"), "{t}");
    }

    /// A folder with a regular `gambatte_libretro.so` and `fuse_libretro.so.1`.
    fn cores_folder() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gambatte_libretro.so"), b"other core").unwrap();
        std::fs::write(dir.path().join("fuse_libretro.so.1"), b"fuse core").unwrap();
        dir
    }

    #[test]
    fn a_core_link_to_another_core_is_refused_and_both_paths_are_named() {
        let spectrum = by_id("spectrum-48k-fuse").unwrap();
        let dir = cores_folder();
        let given = dir.path().join("fuse_libretro.so");
        let other = dir.path().join("gambatte_libretro.so");
        std::os::unix::fs::symlink(&other, &given).unwrap();
        let r = resolve_core(spectrum, &given).unwrap_err();
        let real = std::fs::canonicalize(&other).unwrap();
        assert!(r.contains(&given.display().to_string()), "{r}");
        assert!(r.contains(&real.display().to_string()), "{r}");
        assert!(
            r.contains("a different core") && r.contains("Nothing was started"),
            "{r}"
        );
    }

    #[test]
    fn a_core_link_to_a_versioned_file_of_the_same_core_is_launched_resolved() {
        let spectrum = by_id("spectrum-48k-fuse").unwrap();
        let dir = cores_folder();
        let given = dir.path().join("fuse_libretro.so");
        std::os::unix::fs::symlink("fuse_libretro.so.1", &given).unwrap();
        let real = resolve_core(spectrum, &given).unwrap();
        assert_eq!(
            real,
            std::fs::canonicalize(dir.path().join("fuse_libretro.so.1")).unwrap()
        );
        for name in [
            "fuse_libretro.so",
            "fuse_libretro.so.1",
            "fuse_libretro.so.12",
            "fuse_libretro.so.1.2.3",
        ] {
            assert!(is_core_file_name(name, "fuse_libretro"), "{name}");
        }
        for name in [
            "fuse_libretro.so.",
            "fuse_libretro.so.1.",
            "fuse_libretro.so..1",
            "fuse_libretro.so.1..2",
            "fuse_libretro.so.1a",
            "fuse_libretro.sox",
            "fuse_libretro_old.so",
            "xfuse_libretro.so.1",
        ] {
            assert!(!is_core_file_name(name, "fuse_libretro"), "{name}");
        }
    }

    #[test]
    fn a_regular_core_file_is_accepted_as_its_real_path() {
        let spectrum = by_id("spectrum-48k-fuse").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let given = dir.path().join("fuse_libretro.so");
        std::fs::write(&given, b"fuse core").unwrap();
        assert_eq!(
            resolve_core(spectrum, &given).unwrap(),
            std::fs::canonicalize(&given).unwrap()
        );
        // A folder with the core's name is not a core.
        let folder = tempfile::tempdir().unwrap();
        let fake = folder.path().join("fuse_libretro.so");
        std::fs::create_dir(&fake).unwrap();
        assert!(
            resolve_core(spectrum, &fake)
                .unwrap_err()
                .contains("not a regular file")
        );
    }

    #[test]
    fn a_broken_core_link_is_refused_and_names_its_target() {
        let spectrum = by_id("spectrum-48k-fuse").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let given = dir.path().join("fuse_libretro.so");
        let missing = dir.path().join("fuse_libretro.so.9");
        std::os::unix::fs::symlink(&missing, &given).unwrap();
        let r = resolve_core(spectrum, &given).unwrap_err();
        assert!(r.contains(&given.display().to_string()), "{r}");
        assert!(
            r.contains(&missing.display().to_string()) && r.contains("does not exist"),
            "{r}"
        );
    }

    #[test]
    fn closing_says_what_happened_to_scratch() {
        let ok = StopOutcome::ClosedOnQuit(ExitStatus::from_raw(0));
        let removed = Discard::Removed {
            files: 1,
            dirs: 1,
            links: 0,
            bytes: 1,
        };
        assert!(closing_notice(&ok, &removed).contains("Scratch data discarded"));
        let kept = Discard::Kept {
            folder: "/s/session-1".into(),
            reason: "the marker does not hold this session's token".into(),
        };
        let t = closing_notice(&ok, &kept);
        assert!(
            t.contains("kept in /s/session-1") && !t.contains("discarded"),
            "{t}"
        );
        let crashed = StopOutcome::ClosedOnQuit(ExitStatus::from_raw(134));
        assert!(closing_notice(&crashed, &kept).starts_with("The finder stopped unexpectedly."));
        let partly = Discard::PartlyRemoved {
            folder: "/s/session-1".into(),
            reason: "removal stopped part way: denied".into(),
            remaining: None,
        };
        let t = closing_notice(&ok, &partly);
        assert!(t.contains("only partly removed from /s/session-1"), "{t}");
        assert!(!stopped(&StopOutcome::StillRunning { pid: 1 }));
        assert!(stopped(&StopOutcome::ForceClosed(ExitStatus::from_raw(15))));
        // A crash has ended: its folder may be discarded (after its output
        // is kept), and the closing says it crashed by itself.
        let segv = StopOutcome::Crashed {
            status: ExitStatus::from_raw(139),
            after_sigterm: false,
        };
        assert!(stopped(&segv));
        assert!(closing_notice(&segv, &kept).starts_with("RetroArch crashed by itself"));
    }

    /// Practical acceptance 2026-11-26: the crash's logs were lost with the
    /// scratch folder. They are kept first, and survive the discard.
    #[test]
    fn retroarch_output_is_kept_before_scratch_is_discarded() {
        use std::os::unix::fs::PermissionsExt as _;
        let parent = tempfile::tempdir().unwrap();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let parent = std::fs::canonicalize(parent.path()).unwrap();
        let scratch = ScratchFolder::create(&parent).unwrap();
        let logs = scratch.scratch().join("logs");
        std::fs::create_dir(&logs).unwrap();
        std::fs::write(logs.join("retroarch.log"), "[INFO] [Core]: loaded\n").unwrap();
        let kept_dir = tempfile::tempdir().unwrap();
        let dir = Ok(kept_dir.path().join("cheat-finder-logs"));
        let kept = keep_output(&dir, &scratch, "it crashed", b"GameMode ERROR: x\n");
        let path = kept.clone().unwrap();
        assert!(matches!(scratch.discard(), Discard::Removed { .. }));
        let text = std::fs::read_to_string(&path).unwrap();
        for part in [
            "reason: it crashed",
            "GameMode ERROR: x",
            "[INFO] [Core]: loaded",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // The closing says where, in its text and its JSON.
        let reply = with_kept_log(
            start_failure_closing(Discard::Kept {
                folder: "/s/session-1".into(),
                reason: "r".into(),
            }),
            Some(&kept),
        );
        assert!(
            reply.text.contains("RetroArch's output was kept in"),
            "{}",
            reply.text
        );
        assert_eq!(reply.json["kept_log"], json!(path.display().to_string()));
        assert_eq!(reply.json["notice"], json!(reply.text));
    }

    /// Review should-fix 1: a RetroArch that never started leaves no log
    /// (an empty one would use up the kept-log allowance).
    #[test]
    fn only_a_launched_retroarch_has_its_output_kept() {
        use crate::cheat_finder::retroarch_stdin::SpawnError;
        let not_started = FinderStartError::Spawn {
            error: SpawnError {
                error: std::io::Error::from(std::io::ErrorKind::NotFound),
                stop: None,
            },
            bus: StopOutcome::ForceClosed(ExitStatus::from_raw(0)),
        };
        assert!(!retroarch_launched(&not_started));
        let started = FinderStartError::Spawn {
            error: SpawnError {
                error: std::io::Error::other("stderr reader"),
                stop: Some(StopOutcome::ForceClosed(ExitStatus::from_raw(15))),
            },
            bus: StopOutcome::ForceClosed(ExitStatus::from_raw(0)),
        };
        assert!(retroarch_launched(&started));
        for refused in [
            FinderStartError::Config("c".into()),
            FinderStartError::CoreInfo("i".into()),
            FinderStartError::Scratch("s".into()),
            FinderStartError::Bus("b".into()),
        ] {
            assert!(!retroarch_launched(&refused), "{refused}");
        }
    }

    /// Review should-fix 3: the reason shown in the GUI, the CLI, JSON and
    /// the kept log is redacted too.
    #[test]
    fn a_start_reason_never_shows_a_credential() {
        let e = FinderStartError::Config("seed has webdav_password = hunter2".into());
        let r = start_reason(&e);
        assert!(
            !r.contains("hunter2") && r.contains(kept_log::REDACTED_LINE),
            "{r}"
        );
        let plain = FinderStartError::Config("the core could not be read".into());
        assert_eq!(start_reason(&plain), plain.to_string());
    }

    /// A log that cannot be kept is said plainly, never skipped silently.
    #[test]
    fn a_log_that_cannot_be_kept_is_reported() {
        use std::os::unix::fs::PermissionsExt as _;
        let parent = tempfile::tempdir().unwrap();
        std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let parent = std::fs::canonicalize(parent.path()).unwrap();
        let scratch = ScratchFolder::create(&parent).unwrap();
        let kept = keep_output(&Err("HOME is not set".into()), &scratch, "r", b"");
        let err = kept.clone().unwrap_err();
        assert!(err.contains("HOME is not set"), "{err}");
        let reply = with_kept_log(start_failure_closing(scratch.discard()), Some(&kept));
        assert!(reply.text.contains("could not be kept"), "{}", reply.text);
        assert!(reply.json["kept_log_error"].is_string());
    }
}
