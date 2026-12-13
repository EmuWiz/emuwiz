//! [`MemoryBackend`] over RetroArch's stdin command channel. Read-only.
//!
//! - **Memory map.** RetroArch does not publish its memory map over this
//!   channel, so it is discovered by reading (see [`DiscoveryPlan`]). Each
//!   discovered descriptor's end is where a reply came back shorter than
//!   asked. Every later read must return exactly
//!   `min(requested, descriptor end - address)` bytes; any other count, a
//!   refusal inside the map, or bytes outside it is an error.
//! - **Nothing is assumed about the regions.** Kind, bank, domain and byte
//!   order are `NotReported`; per-core profiles (Stage D) may fill them.
//! - **Reads are capped.** No request asks for more than
//!   [`StdinOptions::request_cap`], itself at most [`MAX_REQUEST`]: RetroArch
//!   sizes its reply buffer from the requested length before clamping it,
//!   and a longer reply would not fit one stdout line ([`MAX_LINE`]).
//! - **Pause and frame steps.** `PAUSE_TOGGLE` and `FRAMEADVANCE` set a
//!   "key" bit that RetroArch acts on only on an edge (set now, clear on the
//!   previous poll), and every input poll clears the bit. RetroArch 1.21.0
//!   polls stdin at the end of its state check while paused, acts on the
//!   bits in the next loop iteration, and the stepped frame's own input
//!   poll reads whatever is queued next. So each command is sent with a
//!   `GET_STATUS`, and a second `GET_STATUS` is awaited before anything
//!   else; that second reply is answered by the stepped frame's input poll.
//!   The next request is then served only after the frame has finished
//!   **if the core polls input once per frame**. That is a per-core fact
//!   ([`InputPolling`]); a core that polls several times per frame could
//!   have a read served mid-frame, or a command bit cleared by a second
//!   poll. Without [`InputPolling::OncePerFrameObserved`] no count is
//!   [`FrameBasis::CountedVerified`].
//! - **Frame numbers.** The status reply has no frame number, so the
//!   adapter counts the single frames it steps. A count starts (new epoch)
//!   whenever the adapter pauses the game, and stops when the game resumes.
//! - **Witness.** A per-frame counter in game memory may confirm each step:
//!   one from a profile (the Spectrum's `FRAMES` at 0x5C78), or one found
//!   at setup by the engine's own unknown-value scan ("increased by 1" over
//!   single frame steps). Every step gets one of three verdicts:
//!   - **Verified**: the witness moved by exactly one.
//!   - **Unverified**: no usable witness: none, or it is frozen or moves
//!     irregularly (many games switch off or replace the ROM routine that
//!     updates `FRAMES`). The step is allowed; counts are
//!     [`FrameBasis::CountedUnverified`] and intervals are "stated, unverified".
//!   - **Contradicted**: a *trusted profile* witness (one that moved exactly
//!     once per step [`TRUST_AFTER`] times in a row) moved, but not by one.
//!     The step is refused, the count ends, and that witness is rejected for
//!     the rest of the session ([`WitnessState::Rejected`]): later steps are
//!     Unverified. A witness found by the search never contradicts:
//!     disagreement only makes it Unverified.
//!
//!   A verified count is also re-checked whenever it is read and before
//!   each step: the trusted witness must still equal its value at the start
//!   of the count plus the steps counted. If anything moved the game in
//!   between (the generated config unbinds the hotkeys that could), the
//!   count ends. Any error after `FRAMEADVANCE` was sent ends the count too.
//!
//!   A search candidate must go up by exactly one on every single step and
//!   stay unchanged across two paused snapshots with no step between them.
//!   Ties go to the lowest address.
//!
//!   Limit: a step that silently did not run looks exactly like a frozen
//!   witness, so it is Unverified, not Contradicted. Only a witness that
//!   moves can contradict.

use std::time::Duration;

use archivefs_memscan::{
    BackendError, BackendReport, ByteOrder, Capabilities, CapabilityStatus, ContentIdentity,
    FrameBasis, FrameCount, MemoryBackend, REQUEST_CAP_STDIN, ReadReply, Region, RegionId, Value,
    ValueType,
};

use super::link::{Link, MAX_LINE, Noise};
use super::protocol::{ContentStatus, MAX_ADDRESS, MemoryReply, Request, Status};
use super::registrations::{ErrorLog, Seen};
use crate::cheat_finder::core_ram::{
    Binding, Layout, MAX_READ, RETROARCH_VERSION, RamMap, RamRead,
};

/// A counter in game memory expected to move by one each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameWitness {
    pub address: u64,
    /// 1, 2 or 4 bytes.
    pub width: usize,
    pub order: ByteOrder,
}

impl FrameWitness {
    /// The ZX Spectrum's `FRAMES` system variable (Fuse 48K, measured in the spike).
    pub const SPECTRUM_FRAMES: Self = Self {
        address: 0x5C78,
        width: 2,
        order: ByteOrder::Little,
    };
}

/// Largest read request: its reply (3 characters per byte plus a header of
/// at most 64) must fit one [`MAX_LINE`] stdout line.
pub const MAX_REQUEST: usize = (MAX_LINE - 64) / 3;

/// How often the core reads input in one `retro_run` (see the module docs).
/// A per-core profile fact; never assumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputPolling {
    /// Not measured for this core: counts are never verified.
    Unknown,
    /// Observed once per frame for this core. Fuse 48K only so far: in the
    /// live sandbox runs every one of its single steps moved `FRAMES` by
    /// exactly one and snapshots were never torn (indirect evidence).
    OncePerFrameObserved,
}

/// Consecutive exact ticks before a witness is trusted (and can contradict).
pub const TRUST_AFTER: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessSource {
    Profile,
    FoundByScan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WitnessState {
    None,
    /// Not (or no longer) trusted: it can verify a step but not contradict one.
    Candidate {
        witness: FrameWitness,
        source: WitnessSource,
        exact_ticks: u32,
    },
    Trusted {
        witness: FrameWitness,
        source: WitnessSource,
    },
    /// It contradicted a step. Never read or trusted again this session.
    Rejected {
        witness: FrameWitness,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiedReason {
    NoWitness,
    WitnessFrozen,
    WitnessIrregular {
        moved: u64,
    },
    /// The witness was rejected after a contradiction.
    WitnessRejected,
}

/// The verdict on one frame step. A contradicted step is an error instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepVerdict {
    Verified,
    Unverified(UnverifiedReason),
}

/// Optional witness search at setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WitnessSearch {
    /// Single frame steps to narrow over (at least 2).
    pub steps: u32,
    /// Skip the search when the memory map is larger than this.
    pub max_bytes: u64,
}

impl WitnessSearch {
    pub const DEFAULT: Self = Self {
        steps: 4,
        max_bytes: 1024 * 1024,
    };
}

/// Where to look for memory. Small regions between probe points can be
/// missed; a profile states the plan for each core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryPlan {
    /// Probe one byte every `step` from 0 up to `end`.
    pub end: u64,
    pub step: u64,
    /// Also probe one byte per MiB from max(end, 16 MiB) to 4 GiB.
    pub probe_high: bool,
}

impl DiscoveryPlan {
    /// A 64 KiB 8-bit machine (Spectrum 48K, Game Boy).
    pub const SIXTY_FOUR_K: Self = Self {
        end: 0x1_0000,
        step: 0x100,
        probe_high: false,
    };
}

/// How long one status round trip may take once content runs.
pub const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdinOptions {
    pub reply_timeout: Duration,
    /// For the first status, while content loads.
    pub startup_timeout: Duration,
    pub discovery: DiscoveryPlan,
    /// A witness from a profile, if the core has one.
    pub frame_witness: Option<FrameWitness>,
    /// Search for a witness when the profile has none or it does not tick.
    pub witness_search: Option<WitnessSearch>,
    /// Largest read request, 1..=[`MAX_REQUEST`].
    pub request_cap: usize,
    /// A per-core profile fact; see [`InputPolling`].
    pub input_polling: InputPolling,
    /// The core as the caller knows it (RetroArch does not report it here).
    pub core_label: String,
    /// Stage A: this core's memory is reached through the CORE_RAM commands.
    pub core_ram: Option<&'static Binding>,
}

impl StdinOptions {
    pub fn new(core_label: impl Into<String>, discovery: DiscoveryPlan) -> Self {
        Self {
            reply_timeout: DEFAULT_REPLY_TIMEOUT,
            startup_timeout: Duration::from_secs(30),
            discovery,
            frame_witness: None,
            witness_search: Some(WitnessSearch::DEFAULT),
            request_cap: REQUEST_CAP_STDIN,
            input_polling: InputPolling::Unknown,
            core_label: core_label.into(),
            core_ram: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FrameState {
    epoch: u32,
    value: u64,
    live: bool,
    /// Every step in this epoch was Verified.
    verified: bool,
    /// The trusted witness's value when this count started.
    witness_base: Option<u64>,
}

/// Stage A: the verified memory and the log that would say it changed.
#[derive(Debug)]
struct Ram {
    map: RamMap,
    log: ErrorLog,
}

impl Ram {
    /// The memory is still the one that was verified: no registration line
    /// since, and the log can still be relied on.
    fn check(&self) -> Result<(), String> {
        same_memory(&self.log.barrier(), self.map.lines())
    }
}

pub(crate) fn same_memory(seen: &Seen, lines: u64) -> Result<(), String> {
    if let Some(why) = &seen.closed {
        return Err(why.clone());
    }
    if seen.unreadable || seen.lines != lines {
        return Err("the game's memory was set up again (a reset or another game)".into());
    }
    Ok(())
}

pub struct RetroArchStdinBackend {
    link: Link,
    options: StdinOptions,
    report: BackendReport,
    regions: Vec<Region>,
    /// Discovered descriptors: `(start, len)`, sorted, non-overlapping.
    segments: Vec<(u64, u64)>,
    capabilities: Capabilities,
    frames: FrameState,
    witness: WitnessState,
    last_step: Option<StepVerdict>,
    ram: Option<Ram>,
    /// Spectrum 128K: every RAM bank, from states ([`super::banks`]).
    banks: Option<super::banks::Banks>,
}

fn identity_of(status: &ContentStatus) -> ContentIdentity {
    ContentIdentity {
        content_name: status.basename.clone(),
        content_crc32: Some(status.crc32),
    }
}

impl RetroArchStdinBackend {
    /// Waits for RetroArch to answer, discovers memory, and measures pause
    /// (and, with a [`FrameCheck`], frame stepping). Leaves the game paused.
    /// The command link, for [`crate::cheat_finder::write_op::write_once`]
    /// only. A write changes memory behind this backend's search state; the
    /// search that follows must be told (Phase 2 W2+).
    pub(crate) fn link_mut(&mut self) -> &mut Link {
        if let Some(banks) = self.banks.as_mut() {
            banks.forget();
        }
        &mut self.link
    }

    /// Stage A: the link with the verified memory and its log, for a write.
    pub(crate) fn ram_parts(&mut self) -> Option<(&mut Link, &RamMap, &ErrorLog)> {
        let ram = self.ram.as_ref()?;
        Some((&mut self.link, &ram.map, &ram.log))
    }

    /// Stage A: the verified memory.
    pub(crate) fn ram_map(&self) -> Option<&RamMap> {
        self.ram.as_ref().map(|r| &r.map)
    }

    pub fn connect(link: Link, options: StdinOptions) -> Result<Self, BackendError> {
        Self::connect_with_log(link, options, None)
    }

    /// [`Self::connect`] with RetroArch's live log, which a core that is
    /// reached through the CORE_RAM commands needs ([`StdinOptions::core_ram`]).
    pub fn connect_with_log(
        mut link: Link,
        options: StdinOptions,
        log: Option<ErrorLog>,
    ) -> Result<Self, BackendError> {
        if options.request_cap == 0 || options.discovery.step == 0 {
            return Err(BackendError::Refused(
                "request size and discovery step must be at least 1".into(),
            ));
        }
        if options.request_cap > MAX_REQUEST {
            return Err(BackendError::Refused(format!(
                "request size {} is above the largest safe request ({MAX_REQUEST})",
                options.request_cap
            )));
        }
        link.send(&[Request::GetStatus])?;
        let first = match link.expect_status(options.startup_timeout)? {
            Status::Contentless => {
                return Err(BackendError::Refused(
                    "RetroArch is running without a game loaded".into(),
                ));
            }
            Status::Content(s) => s,
        };
        link.send(&[Request::Version, Request::GetStatus])?;
        let (_, versions) = link.expect_status_with_versions(options.reply_timeout)?;
        // Exactly one bare version line, or the version is not known.
        let frontend_version = match versions.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        let report = BackendReport {
            frontend: "RetroArch".into(),
            frontend_version,
            core: options.core_label.clone(),
            system_label: Some(first.system.clone()),
            identity: identity_of(&first),
        };
        let mut backend = Self {
            link,
            options,
            report,
            regions: Vec::new(),
            segments: Vec::new(),
            capabilities: Capabilities::untested(),
            frames: FrameState {
                epoch: 0,
                value: 0,
                live: false,
                verified: false,
                witness_base: None,
            },
            witness: WitnessState::None,
            last_step: None,
            ram: None,
            banks: None,
        };
        match backend.options.core_ram {
            Some(binding) => backend.verify_ram(binding, log)?,
            None => backend.discover()?,
        }
        if backend.segments.is_empty() {
            return Err(BackendError::Refused(
                "no readable memory was found (the core may have no memory map)".into(),
            ));
        }
        let caps = &mut backend.capabilities;
        caps.scan = CapabilityStatus::Measured;
        caps.write = CapabilityStatus::Unsupported;
        caps.freeze = CapabilityStatus::Unsupported;
        caps.savestate = CapabilityStatus::Unsupported;
        caps.export = CapabilityStatus::Unsupported;
        caps.debugger = CapabilityStatus::Unsupported;
        // Observe both transitions before calling pause usable.
        if backend.status()?.paused {
            backend.resume()?;
        }
        backend.pause()?;
        backend.capabilities.pause = CapabilityStatus::Measured;
        backend.set_up_witness()?;
        if matches!(backend.witness, WitnessState::Trusted { .. }) {
            backend.capabilities.frame_advance = CapabilityStatus::Measured;
        }
        // Setup steps are not part of any count the caller uses.
        backend.start_count()?;
        Ok(backend)
    }

    /// Profile witness first; if it does not become trusted, search.
    fn set_up_witness(&mut self) -> Result<(), BackendError> {
        if let Some(witness) = self.options.frame_witness {
            self.witness = WitnessState::Candidate {
                witness,
                source: WitnessSource::Profile,
                exact_ticks: 0,
            };
            for _ in 0..TRUST_AFTER {
                self.frame_advance()?;
            }
            if matches!(self.witness, WitnessState::Trusted { .. }) {
                return Ok(());
            }
        }
        let Some(search) = self.options.witness_search else {
            return Ok(());
        };
        if let Some(found) = self.search_witness(search)? {
            let profile = self.witness;
            self.witness = WitnessState::Candidate {
                witness: found,
                source: WitnessSource::FoundByScan,
                exact_ticks: 0,
            };
            for _ in 0..TRUST_AFTER {
                self.frame_advance()?;
            }
            if !matches!(self.witness, WitnessState::Trusted { .. }) {
                self.witness = profile;
            }
        }
        Ok(())
    }

    /// The engine's unknown-value scan over single steps: bytes that went up
    /// by exactly one on every step, from 255 to 0 included, and did not
    /// change while paused with no step. The lowest such address is returned.
    fn search_witness(
        &mut self,
        search: WitnessSearch,
    ) -> Result<Option<FrameWitness>, BackendError> {
        let total: u64 = self.segments.iter().map(|(_, l)| l).sum();
        if total > search.max_bytes || search.steps < 2 {
            return Ok(None);
        }
        // Steps during the search are judged against no witness.
        let saved = std::mem::replace(&mut self.witness, WitnessState::None);
        let result = self.search_witness_steps(search);
        self.witness = saved;
        result
    }

    fn search_witness_steps(
        &mut self,
        search: WitnessSearch,
    ) -> Result<Option<FrameWitness>, BackendError> {
        use archivefs_memscan::{
            Cancellation, CandidateLimits, InitialScan, Narrow, NoProgress, ScanSpec,
            SnapshotOptions, initial_scan, narrow, take_snapshot,
        };
        let identity = self.identity()?;
        let options = SnapshotOptions::default();
        let cancel = Cancellation::new();
        let limits = CandidateLimits::default();
        let snap = |b: &mut Self| {
            take_snapshot(b, &identity, None, &options, &NoProgress, &cancel)
                .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))
        };
        let spec = ScanSpec::new(ValueType::U8);
        let mut previous = snap(self)?;
        let mut sets = vec![
            initial_scan(&previous, &spec, &InitialScan::Unknown, &limits, &cancel)
                .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))?,
        ];
        // The engine compares without wrap-around, so a byte going from 255
        // to 0 is its own drop of exactly 255. One set per step it happened at.
        let ticked = Narrow::IncreasedBy(Value::U8(1));
        let wrapped = Narrow::DecreasedBy(Value::U8(255));
        for _ in 0..search.steps {
            self.frame_advance()?;
            let current = snap(self)?;
            let mut next = Vec::with_capacity(sets.len() + 1);
            for how in [&ticked, &wrapped] {
                for set in &sets {
                    let set = narrow(set, &previous, &current, how, &limits, &cancel)
                        .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))?;
                    if !set.is_empty() {
                        next.push(set);
                    }
                }
            }
            sets = next;
            previous = current;
            if sets.is_empty() {
                return Ok(None);
            }
        }
        // Paused, no step: a real frame counter cannot move.
        let still = snap(self)?;
        let mut lowest: Option<u64> = None;
        for set in &sets {
            let set = narrow(set, &previous, &still, &Narrow::Unchanged, &limits, &cancel)
                .map_err(|e| BackendError::Protocol(format!("witness search: {e}")))?;
            let first = set.iter().next().map(|c| c.address);
            lowest = lowest.into_iter().chain(first).min();
        }
        Ok(lowest.map(|address| FrameWitness {
            address,
            width: 1,
            order: ByteOrder::Little,
        }))
    }

    pub fn witness(&self) -> WitnessState {
        self.witness
    }

    /// The verdict on the most recent frame step.
    pub fn last_step(&self) -> Option<StepVerdict> {
        self.last_step
    }

    pub fn noise(&self) -> Noise {
        self.link.noise()
    }

    pub fn report(&self) -> &BackendReport {
        &self.report
    }

    /// Discovered descriptors, `(start, len)`.
    pub fn segments(&self) -> &[(u64, u64)] {
        &self.segments
    }

    /// Asks RetroArch to quit twice, on separate main-loop passes (best
    /// effort, also on a broken link), in case `quit_press_twice` is on.
    /// Stopping the process is the session's job.
    pub(super) fn send_quit_twice(&mut self) {
        self.link.send_quit();
        // Like an edge command: two status round trips so the second QUIT
        // is a new key press. Errors are expected once RetroArch has quit.
        let _ = self.link.send(&[Request::GetStatus]);
        let _ = self.link.expect_status(self.timeout());
        let _ = self.status();
        self.link.send_quit();
    }

    fn timeout(&self) -> Duration {
        self.options.reply_timeout
    }

    /// The content status (paused, system, basename, CRC), for the write
    /// binding ([`super::session::FinderSession::write_binding`]).
    pub(crate) fn content_status(&mut self) -> Result<ContentStatus, BackendError> {
        self.status()
    }

    fn status(&mut self) -> Result<ContentStatus, BackendError> {
        self.link.send(&[Request::GetStatus])?;
        match self.link.expect_status(self.timeout())? {
            Status::Content(s) => Ok(s),
            Status::Contentless => Err(BackendError::NotRunning),
        }
    }

    /// Sends `request` with a status, then awaits a second status that is
    /// read in a later main-loop pass. Returns that second status.
    fn edge_command(&mut self, request: Request) -> Result<ContentStatus, BackendError> {
        self.link.send(&[request, Request::GetStatus])?;
        self.link.expect_status(self.timeout())?;
        self.status()
    }

    /// The paused moment the adapter is counting from; `None` while the game
    /// may be running.
    /// Sends a request that runs one frame, counted but not verified.
    pub(super) fn uncounted_step(&mut self, requests: &[Request]) -> Result<(), BackendError> {
        let live = std::mem::take(&mut self.frames.live);
        self.link.send(requests)?;
        self.link.expect_status(self.timeout())?;
        if !self.status()?.paused {
            return Err(BackendError::Protocol(
                "FRAMEADVANCE left the game running".into(),
            ));
        }
        self.frames.live = live;
        self.frames.verified = false;
        self.frames.value += 1;
        Ok(())
    }

    pub(super) fn paused_moment(&self) -> Option<(u32, u64)> {
        self.frames
            .live
            .then_some((self.frames.epoch, self.frames.value))
    }

    pub(super) fn banks_mut(&mut self) -> Option<&mut super::banks::Banks> {
        self.banks.as_mut()
    }

    pub(super) fn set_banks(&mut self, banks: super::banks::Banks) {
        self.banks = Some(banks);
    }

    /// The link, for this adapter's own reads (what was read stays valid).
    pub(super) fn link(&mut self) -> &mut Link {
        &mut self.link
    }

    pub(super) fn raw_read(&mut self, address: u64, len: u32) -> Result<MemoryReply, BackendError> {
        if self.ram.is_some() {
            return self.ram_read(address, len);
        }
        let address = u32::try_from(address)
            .map_err(|_| BackendError::Refused(format!("{address:#x} is beyond 32 bits")))?;
        self.link
            .send(&[Request::ReadCoreMemory { address, len }])?;
        self.link.expect_memory(self.timeout(), address)
    }

    /// One checked read, on its own.
    fn ram_exchange(&mut self, read: RamRead) -> Result<Option<Vec<u8>>, BackendError> {
        self.link.send(&[Request::ReadCoreRam(read)])?;
        self.link.expect_ram(self.timeout(), read)
    }

    /// Rule R1: the memory RetroArch itself reports for the running game.
    /// No registration line before the first read; exactly one set at the
    /// barrier after its reply; the first byte, the last work-memory byte and
    /// the last registered byte answer, the byte after it is refused; and no
    /// further line through all of that. Anything else refuses the session.
    fn verify_ram(
        &mut self,
        binding: &'static Binding,
        log: Option<ErrorLog>,
    ) -> Result<(), BackendError> {
        let no = |why: String| BackendError::Refused(why);
        let log = log.ok_or_else(|| no("RetroArch's log is not read live".into()))?;
        if self.report.frontend_version.as_deref() != Some(RETROARCH_VERSION) {
            return Err(no(format!(
                "this memory can only be read with RetroArch {RETROARCH_VERSION}; this one reports {}",
                self.report
                    .frontend_version
                    .as_deref()
                    .unwrap_or("no version")
            )));
        }
        if self.report.system_label.as_deref() != Some(binding.system) {
            return Err(no(format!(
                "RetroArch reports system {:?}, not {:?}",
                self.report.system_label.as_deref().unwrap_or(""),
                binding.system
            )));
        }
        let probe = |offset| RamRead::probe(offset).map_err(|r| no(r.0));
        same_memory(&log.barrier(), 0).map_err(|why| {
            no(format!(
                "memory was registered before it was asked for: {why}"
            ))
        })?;
        if self.ram_exchange(probe(0)?)?.is_none() {
            return Err(no("the core gives RetroArch no work memory".into()));
        }
        let seen = log.barrier();
        if let Some(why) = seen.closed {
            return Err(no(why));
        }
        if seen.unreadable {
            return Err(no("RetroArch's memory report could not be read".into()));
        }
        let map = RamMap::verify(binding, &seen.rows, seen.lines).map_err(|r| no(r.0))?;
        for (offset, answers) in [
            (binding.system_len - 1, true),
            (map.total() - 1, true),
            (map.total(), false),
        ] {
            if self.ram_exchange(probe(offset)?)?.is_some() != answers {
                return Err(no(format!(
                    "the memory does not end where RetroArch reported (offset {offset:#x})"
                )));
            }
        }
        let ram = Ram { map, log };
        ram.check().map_err(no)?;
        // Only what calibration proved is searched.
        let (start, len) = (u64::from(binding.base), u64::from(binding.proved_len));
        let mut region = Region::unknown(RegionId(0), start, len);
        region.block_size = Some(len);
        self.segments = vec![(start, len)];
        self.regions = vec![region];
        self.ram = Some(ram);
        Ok(())
    }

    /// A read at machine addresses, from the verified memory only.
    fn ram_read(&mut self, address: u64, len: u32) -> Result<MemoryReply, BackendError> {
        let refused = |why: &str| BackendError::Refused(why.to_string());
        let Some(ram) = self.ram.as_ref() else {
            return Err(refused("the memory was not verified"));
        };
        let binding = ram.map.binding();
        let moved = |why: String| BackendError::Protocol(why);
        ram.check().map_err(moved)?;
        let echoed = u32::try_from(address).map_err(|_| refused("beyond 32 bits"))?;
        let Some(end) = self.segment_end(address) else {
            return Ok(MemoryReply::Refused {
                address: echoed,
                message: "not in the work memory".into(),
            });
        };
        let want = u64::from(len).min(end - address) as u32;
        let first = echoed - binding.base;
        // Whole words where the bytes of a word are swapped.
        let (from, to) = match binding.layout {
            Layout::Identity => (first, first + want),
            Layout::Swap16 => (first & !1, (first + want + 1) & !1),
            Layout::Swap32 => (first & !3, (first + want + 3) & !3),
        };
        let mut bytes = Vec::with_capacity((to - from) as usize);
        let mut at = from;
        while at < to {
            let read = self
                .ram
                .as_ref()
                .ok_or_else(|| refused("the memory was not verified"))?
                .map
                .read(at, (to - at).min(MAX_READ))
                .map_err(|r| BackendError::Refused(r.0))?;
            match self.ram_exchange(read)? {
                Some(part) => bytes.extend(part),
                None => {
                    return Err(BackendError::Protocol(format!(
                        "refused inside the verified memory at offset {at:#x}"
                    )));
                }
            }
            at += read.len();
        }
        match binding.layout {
            Layout::Identity => {}
            Layout::Swap16 => {
                for word in bytes.chunks_exact_mut(2) {
                    word.swap(0, 1);
                }
            }
            Layout::Swap32 => {
                for word in bytes.chunks_exact_mut(4) {
                    word.reverse();
                }
            }
        }
        let skip = (first - from) as usize;
        let bytes = bytes[skip..skip + want as usize].to_vec();
        if let Some(ram) = &self.ram {
            ram.check().map_err(moved)?;
        }
        Ok(MemoryReply::Bytes {
            address: echoed,
            bytes,
        })
    }

    fn mapped(&mut self, address: u64) -> Result<bool, BackendError> {
        Ok(matches!(
            self.raw_read(address, 1)?,
            MemoryReply::Bytes { bytes, .. } if !bytes.is_empty()
        ))
    }

    /// Finds the lowest mapped address of the run containing `hit`, not
    /// below `floor`.
    fn run_start(&mut self, floor: u64, hit: u64) -> Result<u64, BackendError> {
        // Binary search, assuming [start, hit] is contiguous ...
        let (mut lo, mut hi) = (floor, hit);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.mapped(mid)? {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        // ... then verify; fall back to a linear walk if it was not.
        if lo == floor || !self.mapped(lo - 1)? {
            return Ok(lo);
        }
        let mut a = hit;
        while a > floor && self.mapped(a - 1)? {
            a -= 1;
        }
        Ok(a)
    }

    fn discover(&mut self) -> Result<(), BackendError> {
        let plan = self.options.discovery;
        let mut hits = Vec::new();
        let end = plan.end.min(MAX_ADDRESS + 1);
        let mut a = 0u64;
        while a < end {
            if self.mapped(a)? {
                hits.push(a);
            }
            a += plan.step;
        }
        if plan.probe_high {
            let mut a = end.max(0x100_0000);
            while a <= MAX_ADDRESS {
                if self.mapped(a)? {
                    hits.push(a);
                }
                a += 0x10_0000;
            }
        }
        let cap = u32::try_from(self.options.request_cap).unwrap_or(u32::MAX);
        let mut covered = 0u64;
        let mut pieces: Vec<(u64, u64, bool)> = Vec::new(); // (start, len, ended short)
        for hit in hits {
            if hit < covered {
                // A probe point inside what a run's reads returned must
                // answer a read of its own the same way. RetroArch answers a
                // read from the first descriptor holding its start address,
                // so a large descriptor can run over others: Gambatte
                // publishes 32 KiB of cart RAM at 0xA000, and a read there
                // returns all of it, while 0xC000 on its own is work RAM.
                // Where the lengths disagree, the run is cut at the probe
                // point and a new run starts there.
                let Some(i) = pieces
                    .iter()
                    .rposition(|&(s, l, _)| s <= hit && hit < s + l)
                else {
                    continue;
                };
                let (start, len, short) = pieces[i];
                let want = (start + len - hit).min(u64::from(cap));
                let ask = u32::try_from((want + 1).min(u64::from(cap))).unwrap_or(cap);
                let got = match self.raw_read(hit, ask)? {
                    MemoryReply::Bytes { bytes, .. } => bytes.len() as u64,
                    _ => 0,
                };
                if got == want || (!short && got > want) {
                    continue;
                }
                pieces.truncate(i);
                pieces.push((start, hit - start, true));
                covered = hit;
            }
            let floor = covered.max(hit.saturating_sub(plan.step - 1));
            let mut addr = self.run_start(floor, hit)?;
            loop {
                if addr > MAX_ADDRESS {
                    break;
                }
                match self.raw_read(addr, cap)? {
                    MemoryReply::Bytes { bytes, .. } if !bytes.is_empty() => {
                        let n = bytes.len() as u64;
                        pieces.push((addr, n, n < u64::from(cap)));
                        addr += n;
                    }
                    _ => break,
                }
            }
            if addr <= hit {
                return Err(BackendError::Protocol(format!(
                    "{hit:#x} answered a probe but not a read from {addr:#x}"
                )));
            }
            covered = addr;
        }
        // A piece that filled the request continues into the next one.
        let mut segments: Vec<(u64, u64)> = Vec::new();
        let mut open = false;
        for (start, len, short) in pieces {
            match segments.last_mut() {
                Some((s, l)) if open && *s + *l == start => *l += len,
                _ => segments.push((start, len)),
            }
            open = !short;
        }
        let mut regions: Vec<Region> = Vec::new();
        for &(start, len) in &segments {
            match regions.last_mut() {
                Some(r) if r.start + r.len == start => {
                    r.len += len;
                    r.block_size = r.block_size.map(|b| b.max(len));
                }
                _ => {
                    let mut r = Region::unknown(RegionId(regions.len() as u32), start, len);
                    r.block_size = Some(len);
                    regions.push(r);
                }
            }
        }
        self.segments = segments;
        self.regions = regions;
        Ok(())
    }

    fn segment_end(&self, address: u64) -> Option<u64> {
        self.segments
            .iter()
            .find(|(s, l)| address >= *s && address < s + l)
            .map(|(s, l)| s + l)
    }

    /// A read of the running memory itself, inside the request cap.
    fn read_live(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        let segment_end = self.segment_end(addr);
        // Never ask past the segment: a segment discovery cut out of a larger
        // descriptor (cart RAM over work RAM) would otherwise be answered with
        // the descriptor's bytes beyond it.
        let len = match segment_end {
            Some(end) => (max_len as u64).min(end - addr),
            None => max_len as u64,
        };
        let len = u32::try_from(len).unwrap_or(u32::MAX);
        match self.raw_read(addr, len)? {
            MemoryReply::Refused { message, .. } => match segment_end {
                Some(_) => Err(BackendError::Protocol(format!(
                    "refused inside the discovered map at {addr:#x}: {message}"
                ))),
                None => Err(BackendError::Refused(message)),
            },
            MemoryReply::Bytes { bytes, .. } => {
                let Some(end) = segment_end else {
                    return Err(BackendError::Protocol(format!(
                        "{} bytes returned at {addr:#x}, outside the discovered map",
                        bytes.len()
                    )));
                };
                let expected = u64::from(len).min(end - addr);
                if bytes.len() as u64 != expected {
                    return Err(BackendError::Protocol(format!(
                        "expected exactly {expected} bytes at {addr:#x}, got {}",
                        bytes.len()
                    )));
                }
                Ok(ReadReply {
                    echoed_addr: addr,
                    bytes,
                })
            }
        }
    }

    fn read_witness(&mut self, check: FrameWitness) -> Result<u64, BackendError> {
        let ty = match check.width {
            1 => ValueType::U8,
            2 => ValueType::U16,
            4 => ValueType::U32,
            _ => {
                return Err(BackendError::Refused(
                    "witness width must be 1, 2 or 4".into(),
                ));
            }
        };
        // Always live: a saved state is a frame old, and taking one steps.
        let reply = self.read_live(check.address, check.width)?;
        Value::decode(ty, &reply.bytes, check.order)
            .and_then(|v| v.as_i128())
            .map(|v| v as u64)
            .ok_or_else(|| BackendError::Protocol("witness could not be decoded".into()))
    }

    fn counting_witness(&self) -> Option<FrameWitness> {
        match self.witness {
            WitnessState::Trusted { witness, .. } => Some(witness),
            _ => None,
        }
    }

    fn start_count(&mut self) -> Result<(), BackendError> {
        // Only a trusted witness, on a core known to poll input once per
        // frame, can make a fresh count verified.
        let trusted = self
            .counting_witness()
            .filter(|_| self.options.input_polling == InputPolling::OncePerFrameObserved);
        let base = match trusted {
            Some(w) => {
                self.frames.live = false;
                Some(self.read_witness(w)?)
            }
            None => None,
        };
        self.frames = FrameState {
            epoch: self.frames.epoch + 1,
            value: 0,
            live: true,
            verified: base.is_some(),
            witness_base: base,
        };
        Ok(())
    }

    /// For a verified count: does the trusted witness still equal its value
    /// at the start of the count plus the steps counted? If not (or it can
    /// not be read), the count ends.
    fn recheck_count(&mut self) -> Result<(), BackendError> {
        if !(self.frames.live && self.frames.verified) {
            return Ok(());
        }
        let (Some(w), Some(base)) = (self.counting_witness(), self.frames.witness_base) else {
            self.frames.verified = false;
            return Ok(());
        };
        let now = match self.read_witness(w) {
            Ok(v) => v,
            Err(e) => {
                self.frames.live = false;
                return Err(e);
            }
        };
        let mask = width_mask(w.width);
        if now.wrapping_sub(base) & mask != self.frames.value & mask {
            log::warn!(
                "cheat finder: the game moved outside the finder's steps (witness at {:#x}); the frame count ends",
                w.address
            );
            self.frames.live = false;
        }
        Ok(())
    }

    /// Judges one step from the witness's movement and updates its trust.
    fn judge_step(&mut self, moved: Option<u64>) -> Result<StepVerdict, BackendError> {
        let (witness, source, exact, trusted) = match self.witness {
            WitnessState::None => return Ok(StepVerdict::Unverified(UnverifiedReason::NoWitness)),
            WitnessState::Rejected { .. } => {
                return Ok(StepVerdict::Unverified(UnverifiedReason::WitnessRejected));
            }
            WitnessState::Candidate {
                witness,
                source,
                exact_ticks,
            } => (witness, source, exact_ticks, false),
            WitnessState::Trusted { witness, source } => (witness, source, TRUST_AFTER, true),
        };
        let moved = moved.unwrap_or(0);
        let demote = |s: &mut Self| {
            s.witness = WitnessState::Candidate {
                witness,
                source,
                exact_ticks: 0,
            };
        };
        match moved {
            1 => {
                self.witness = if exact + 1 >= TRUST_AFTER {
                    WitnessState::Trusted { witness, source }
                } else {
                    WitnessState::Candidate {
                        witness,
                        source,
                        exact_ticks: exact + 1,
                    }
                };
                Ok(StepVerdict::Verified)
            }
            0 => {
                demote(self);
                Ok(StepVerdict::Unverified(UnverifiedReason::WitnessFrozen))
            }
            moved if trusted && source == WitnessSource::Profile => {
                // Sticky: this witness is never trusted again this session.
                self.witness = WitnessState::Rejected { witness };
                Err(BackendError::Protocol(format!(
                    "contradicted: one frame step moved the trusted witness at {:#x} by {moved}",
                    witness.address
                )))
            }
            moved => {
                demote(self);
                Ok(StepVerdict::Unverified(
                    UnverifiedReason::WitnessIrregular { moved },
                ))
            }
        }
    }
}

impl RetroArchStdinBackend {
    /// Sends `FRAMEADVANCE` and judges the step. The caller ends the count
    /// on any error, since the frame may have run.
    fn step_and_judge(
        &mut self,
        witness: Option<FrameWitness>,
        before: Option<u64>,
    ) -> Result<StepVerdict, BackendError> {
        if !self.edge_command(Request::FrameAdvance)?.paused {
            return Err(BackendError::Protocol(
                "FRAMEADVANCE left the game running".into(),
            ));
        }
        let moved = match (witness, before) {
            (Some(w), Some(before)) => {
                let after = self.read_witness(w)?;
                Some(after.wrapping_sub(before) & width_mask(w.width))
            }
            _ => None,
        };
        self.judge_step(moved)
    }
}

fn width_mask(width: usize) -> u64 {
    if width >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * width)) - 1
    }
}

impl MemoryBackend for RetroArchStdinBackend {
    fn probe(&mut self) -> Result<BackendReport, BackendError> {
        let status = self.status()?;
        let mut report = self.report.clone();
        report.identity = identity_of(&status);
        Ok(report)
    }

    fn regions(&self) -> &[Region] {
        &self.regions
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn identity(&mut self) -> Result<ContentIdentity, BackendError> {
        self.status().map(|s| identity_of(&s))
    }

    fn read(&mut self, addr: u64, max_len: usize) -> Result<ReadReply, BackendError> {
        if max_len == 0 {
            return Err(BackendError::Refused(
                "a read must ask for at least 1 byte".into(),
            ));
        }
        if max_len > self.options.request_cap {
            return Err(BackendError::Refused(format!(
                "a read of {max_len} bytes is above the request cap ({})",
                self.options.request_cap
            )));
        }
        if let Some(bytes) = self.banked_read(addr, max_len)? {
            return Ok(ReadReply {
                echoed_addr: addr,
                bytes,
            });
        }
        self.read_live(addr, max_len)
    }

    fn frame_count(&mut self) -> Result<Option<FrameCount>, BackendError> {
        self.recheck_count()?;
        // A search reads after this: all of it from one state.
        self.take_banks()?;
        let basis = if self.frames.verified {
            FrameBasis::CountedVerified
        } else {
            FrameBasis::CountedUnverified
        };
        Ok(self.frames.live.then_some(FrameCount {
            value: self.frames.value,
            basis,
            epoch: self.frames.epoch,
        }))
    }

    fn is_paused(&mut self) -> Result<bool, BackendError> {
        let paused = self.status()?.paused;
        if !paused {
            self.frames.live = false;
        }
        Ok(paused)
    }

    fn pause(&mut self) -> Result<(), BackendError> {
        if self.status()?.paused {
            if !self.frames.live {
                self.start_count()?;
            }
            return Ok(());
        }
        if !self.edge_command(Request::PauseToggle)?.paused {
            return Err(BackendError::Protocol(
                "PAUSE_TOGGLE did not pause the game".into(),
            ));
        }
        self.start_count()
    }

    fn resume(&mut self) -> Result<(), BackendError> {
        self.frames.live = false;
        if !self.status()?.paused {
            return Ok(());
        }
        if self.edge_command(Request::PauseToggle)?.paused {
            return Err(BackendError::Protocol(
                "PAUSE_TOGGLE did not resume the game".into(),
            ));
        }
        Ok(())
    }

    fn frame_advance(&mut self) -> Result<(), BackendError> {
        if !self.status()?.paused {
            self.frames.live = false;
            return Err(BackendError::Refused(
                "pause the game before stepping a frame".into(),
            ));
        }
        // A count the game moved away from ends here; a new one starts.
        self.recheck_count()?;
        if !self.frames.live {
            self.start_count()?;
        }
        let witness = match self.witness {
            WitnessState::None | WitnessState::Rejected { .. } => None,
            WitnessState::Candidate { witness, .. } | WitnessState::Trusted { witness, .. } => {
                Some(witness)
            }
        };
        let before = witness.map(|w| self.read_witness(w)).transpose()?;
        // From here the frame may have run: any error ends the count.
        let verdict = match self.step_and_judge(witness, before) {
            Ok(v) => v,
            Err(e) => {
                self.frames.live = false;
                return Err(e);
            }
        };
        if verdict != StepVerdict::Verified {
            self.frames.verified = false;
        }
        self.last_step = Some(verdict);
        self.frames.value += 1;
        Ok(())
    }
}
