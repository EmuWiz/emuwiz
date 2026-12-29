//! `emuwiz-cli amiga-trainer-run`: applies an Amiga trainer file to a RUNNING
//! Amiberry through its control socket, for the proof of Option C and for the
//! start step to call. It reads the image and the trainer file and writes
//! nothing to either; the cheats live in the emulator's memory for this run only.
//!
//! Usage: amiga-trainer-run --image <adf|ipf> --trainers <json> --socket <path>
//!        [--seconds N] [--amiga]   (--amiga: the library places an IPF under Amiga)

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use archivefs_core::amiga_adf_trainer::{
    AmigaEmulator, AmigaTrainerContext, TrainerChoices, build_start, hold_values,
    import_amiga_trainers_from_file, inspect_adf_media, inspect_ipf_media, plan_amiga_adf_trainers,
    send_start_script, trainer_key,
};

type CliResult = Result<(), Box<dyn std::error::Error>>;

pub fn run(args: Vec<String>) -> CliResult {
    let mut image = None;
    let mut trainers = None;
    let mut socket = None;
    let mut seconds = 0u64;
    let mut amiga = false;
    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.as_str() {
            "--image" => image = iter.next().map(PathBuf::from),
            "--trainers" => trainers = iter.next().map(PathBuf::from),
            "--socket" => socket = iter.next().map(PathBuf::from),
            "--seconds" => {
                seconds = iter
                    .next()
                    .and_then(|v| v.parse().ok())
                    .ok_or("--seconds needs a whole number")?;
            }
            "--amiga" => amiga = true,
            other => return Err(format!("unknown option {other:?}").into()),
        }
    }
    let (Some(image), Some(trainers), Some(socket)) = (image, trainers, socket) else {
        return Err("needs --image, --trainers and --socket".into());
    };
    let is_ipf = image
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ipf"));
    let media = if is_ipf {
        inspect_ipf_media(&image, None, amiga)
    } else {
        inspect_adf_media(&image, None)
    }
    .map_err(|e| e.to_string())?;
    let import = import_amiga_trainers_from_file(&trainers).map_err(|e| e.to_string())?;
    let plan = plan_amiga_adf_trainers(
        &import,
        &AmigaTrainerContext::for_media(&media),
        &BTreeMap::new(),
    );
    // Every trainer that is for this exact disk is switched on for this run.
    let mut choices = TrainerChoices::default();
    for trainer in &import.trainers {
        choices.set(&plan.media_sha256, &trainer_key(trainer), true);
    }
    let (standings, script) =
        build_start(&plan, &import.trainers, &choices, AmigaEmulator::Amiberry);
    println!("disk sha256 {}", plan.media_sha256);
    for standing in &standings {
        println!(
            "{}: {}{}{}",
            standing.title,
            standing.proof.label(),
            standing
                .not_for_this_version
                .as_deref()
                .map(|why| format!(" — {why}"))
                .unwrap_or_default(),
            standing
                .unsupported_reason
                .as_deref()
                .map(|why| format!(" — {why}"))
                .unwrap_or_default(),
        );
    }
    if script.steps.is_empty() {
        println!("nothing to send for this disk");
        return Ok(());
    }
    let report = send_start_script(&socket, &script)?;
    for (index, outcome) in &report.outcomes {
        println!("trainer {index}: {outcome:?}");
    }
    if seconds > 0 && !report.holds.is_empty() {
        println!("holding {} value(s) for {seconds} s", report.holds.len());
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let holder = scope.spawn(|| hold_values(&socket, &report.holds, &stop));
            let until = Instant::now() + Duration::from_secs(seconds);
            while Instant::now() < until && !holder.is_finished() {
                std::thread::sleep(Duration::from_millis(100));
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            holder.join().expect("hold thread")
        })?;
    }
    println!("done; the image and the trainer file were not written");
    Ok(())
}
