//! `emuwiz-cli transform`: plan, preview, apply, recover, inspect and undo a
//! game's relocation (Project Ouroboros).
//!
//! Every sub-command takes an explicit `--journal` (and `plan` an explicit
//! `--database`); there is no default to the user's real catalogue. Planning,
//! preview, status and Undo planning are read-only. `apply` runs one saved plan,
//! relocation or Undo, and only with the digest that plan's preview printed;
//! `recover` acts on one named transaction. The engine refuses a journal
//! folder that is not beside the plan's own library database. `--help`
//! anywhere prints usage and does nothing else.

use std::path::PathBuf;

use archivefs_core::Database;
use archivefs_core::transform::{
    self, Context, LibraryApproval, Plan, PlanKind, TxnState, engine, plan_relocation_of,
    plan_undo, undo_blocker,
};

pub(crate) const USAGE: &str = "\
usage: emuwiz-cli transform <command> --journal <dir> [options]

  plan    --database <db> --source <file> [--source <file>]... --to <folder>
          [--plan-out <file>] [--json]
          Read-only preview: files, blockers, effects, strategy, digest. A CUE,
          GDI or M3U brings its whole set; give every disc as a --source.
  apply   --plan <file> --digest <sha256>
          Runs exactly that plan (a move, or one from undo-plan or release-plan).
  status  [--txn <id>] [--json]
          Read-only state of one or every transaction.
  recover --txn <id> [--digest <sha256>]
          Finishes or reverses one interrupted operation. --digest (from
          'release-plan') is required for a permanent removal.
  undo-plan --txn <id> [--plan-out <file>]
          Read-only: plans an Undo or explains why it is not available.
  retained [--json]
          Read-only: the originals kept after moves to another drive, their
          sizes, and the total space they take.
  release-plan --txn <id> [--at <file>]... [--plan-out <file>]
          Read-only: checks every file and plans the permanent removal of the
          originals one move kept, or explains why that is not available.
          Apply it with 'apply'; Undo of that move then ends. A game moved or
          renamed by EmuWiz since is found by itself; give --at (every disc)
          for one moved outside EmuWiz, after scanning it.

The journal folder is 'transform-journals-v1' beside the library database.
A move to another drive keeps the original. Only applying a release plan
deletes it, permanently.";

fn wants_help(args: &[String]) -> bool {
    args.is_empty()
        || args
            .iter()
            .any(|a| a == "--help" || a == "-h" || a == "help")
}

/// Whether these arguments change neither game files nor the library
/// database. Anything unknown counts as a writer.
pub fn is_read_only(args: &[String]) -> bool {
    wants_help(args)
        || matches!(
            args[0].as_str(),
            "plan" | "status" | "undo-plan" | "retained" | "release-plan"
        )
}

pub fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    if wants_help(&args) {
        println!("{USAGE}");
        return Ok(());
    }
    let command = args[0].clone();
    let mut rest = args[1..].to_vec();
    let journal = take(&mut rest, "--journal")?
        .map(PathBuf::from)
        .ok_or("--journal <dir> is required")?;
    let ctx = Context::new(journal);
    match command.as_str() {
        "plan" => plan(&ctx, rest),
        "apply" => apply(&ctx, rest),
        "status" => status(&ctx, rest),
        "recover" => recover(&ctx, rest),
        "undo-plan" => undo(&ctx, rest),
        "retained" => retained(&ctx, rest),
        "release-plan" => release(&ctx, rest),
        other => Err(format!("unknown transform command '{other}'\n{USAGE}").into()),
    }
}

fn take(args: &mut Vec<String>, flag: &str) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let Some(pos) = args.iter().position(|a| a == flag) else {
        return Ok(None);
    };
    if pos + 1 >= args.len() {
        return Err(format!("{flag} requires a value").into());
    }
    let value = args.remove(pos + 1);
    args.remove(pos);
    if args.iter().any(|a| a == flag) {
        return Err(format!("{flag} may be given only once").into());
    }
    Ok(Some(value))
}

/// Every value of an option that may be given more than once.
fn take_all(
    args: &mut Vec<String>,
    flag: &str,
) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let mut out = Vec::new();
    while let Some(pos) = args.iter().position(|a| a == flag) {
        if pos + 1 >= args.len() {
            return Err(format!("{flag} requires a value").into());
        }
        out.push(PathBuf::from(args.remove(pos + 1)));
        args.remove(pos);
    }
    Ok(out)
}

fn flag(args: &mut Vec<String>, name: &str) -> bool {
    let had = args.iter().any(|a| a == name);
    args.retain(|a| a != name);
    had
}

fn finish(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(format!("unexpected arguments {args:?}").into())
    }
}

fn plan(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let json = flag(&mut args, "--json");
    let db = take(&mut args, "--database")?.ok_or("--database <db> is required")?;
    let sources = take_all(&mut args, "--source")?;
    if sources.is_empty() {
        return Err("--source <file> is required".into());
    }
    let to = take(&mut args, "--to")?.ok_or("--to <folder> is required")?;
    let out = take(&mut args, "--plan-out")?;
    finish(&args)?;
    let _ = ctx;
    let db = Database::open_read_only(&db)?;
    let preview = plan_relocation_of(&db, &sources, std::path::Path::new(&to));
    if let (Some(out), Some(p)) = (&out, &preview.plan) {
        write_new(out, &engine::plan_bytes(p))?;
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&preview)?);
        return Ok(());
    }
    println!(
        "Relocate {}\n      to {}",
        preview.source.display(),
        preview.destination.display()
    );
    if let Some(s) = preview.strategy {
        println!("Strategy: {s:?}");
    }
    if let Some(d) = &preview.dependencies {
        println!(
            "Dependencies: {} grounded edge(s), {} unknown",
            d.edges, d.unknowns
        );
    }
    for e in &preview.effects {
        println!("  effect: {e}");
    }
    if preview.blockers.is_empty() {
        println!("Plan digest: {}", preview.digest.as_deref().unwrap_or("-"));
        if let Some(out) = out {
            println!("Plan written to {out}");
        }
    } else {
        for b in &preview.blockers {
            println!("  BLOCKED: {b}");
        }
        return Err("relocation is blocked; nothing was planned".into());
    }
    Ok(())
}

fn write_new(path: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn read_plan(path: &str) -> Result<Plan, Box<dyn std::error::Error>> {
    Ok(engine::parse_plan(&std::fs::read(path)?)?)
}

fn report(id: &str, state: &TxnState) {
    println!("{id}: {}", state.label());
    match state {
        TxnState::Blocked {
            reason, safe_facts, ..
        } => {
            println!("  reason: {reason}");
            for f in safe_facts {
                println!("  known: {f}");
            }
        }
        TxnState::Compensated { residue } => {
            for r in residue {
                println!("  retained for review: {}", r.display());
            }
        }
        TxnState::Corrupt { reason } => println!("  reason: {reason}"),
        _ => {}
    }
}

fn exit_for(state: &TxnState) -> Result<(), Box<dyn std::error::Error>> {
    if state.is_success() {
        Ok(())
    } else {
        Err(format!("not complete: {}", state.label()).into())
    }
}

fn apply(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let plan = read_plan(&take(&mut args, "--plan")?.ok_or("--plan <file> is required")?)?;
    let digest = take(&mut args, "--digest")?.ok_or("--digest <sha256> is required (from plan)")?;
    finish(&args)?;
    let ctx = Context::new(&ctx.journal_root).with_approval(LibraryApproval::of_plan(&digest));
    let state = match plan.kind {
        PlanKind::Undo { .. } => transform::apply_undo(&ctx, &plan, &digest),
        PlanKind::Relocate | PlanKind::Release { .. } => transform::apply(&ctx, &plan, &digest),
    }
    .map_err(|e| e.to_string())?;
    report(&plan.txn_id, &state);
    freed(&ctx, &plan.txn_id);
    exit_for(&state)
}

fn status(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let json = flag(&mut args, "--json");
    let txn = take(&mut args, "--txn")?;
    finish(&args)?;
    let rows: Vec<(String, TxnState, Option<Plan>)> = match txn {
        Some(id) => {
            let (s, p) = transform::status(ctx, &id);
            vec![(id, s, p)]
        }
        None => transform::list(ctx),
    };
    if json {
        let out: Vec<_> = rows
            .iter()
            .map(|(id, s, p)| {
                serde_json::json!({
                    "txn": id,
                    "state": s.label(),
                    "success": s.is_success(),
                    "detail": format!("{s:?}"),
                    "source": p.as_ref().map(|p| p.source_path.clone()),
                    "destination": p.as_ref().map(|p| p.destination_path.clone()),
                    "undo_blocker": (matches!(s, TxnState::Complete) && p.as_ref().is_some_and(|p| matches!(p.kind, PlanKind::Relocate)))
                        .then(|| undo_blocker(ctx, id)).flatten(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    for (id, s, p) in &rows {
        report(id, s);
        if let Some(p) = p {
            println!(
                "  {} -> {}",
                p.source_path.display(),
                p.destination_path.display()
            );
        }
    }
    Ok(())
}

fn recover(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let id = take(&mut args, "--txn")?.ok_or("--txn <id> is required")?;
    let digest = take(&mut args, "--digest")?;
    finish(&args)?;
    let approval = match (&digest, transform::status(ctx, &id).1) {
        (None, Some(plan)) if matches!(plan.kind, PlanKind::Release { .. }) => {
            println!("finishing {id} permanently deletes kept originals:");
            for e in &plan.effects {
                println!("  effect: {e}");
            }
            return Err(format!(
                "repeat with --digest {} to approve exactly that",
                transform::plan_digest(&plan)
            )
            .into());
        }
        (Some(digest), _) => LibraryApproval::of_plan(digest),
        (None, _) => LibraryApproval::to_recover(&ctx.journal_root, &id)?,
    };
    let ctx = Context::new(&ctx.journal_root).with_approval(approval);
    let state = transform::recover(&ctx, &id).map_err(|e| e.to_string())?;
    report(&id, &state);
    freed(&ctx, &id);
    if state.is_terminal() {
        Ok(())
    } else {
        Err(format!("still needs attention: {}", state.label()).into())
    }
}

fn freed(ctx: &Context<'_>, id: &str) {
    if let Some(bytes) = transform::reclaimed(ctx, id) {
        println!("  space freed: {bytes} bytes");
    }
}

fn retained(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let json = flag(&mut args, "--json");
    finish(&args)?;
    let list = transform::retained(ctx);
    if json {
        println!("{}", serde_json::to_string_pretty(&list)?);
        return Ok(());
    }
    for r in &list {
        match &r.game {
            Some(game) => println!("{}: {} is at {}", r.txn_id, r.name, game.display()),
            None => println!("{}: {}: not found (use --at)", r.txn_id, r.name),
        }
        for (path, bytes) in &r.files {
            println!("  kept original: {} ({bytes} bytes)", path.display());
        }
    }
    println!(
        "Total reclaimable: {} bytes in {} move(s)",
        list.iter().map(|r| r.reclaimable).sum::<u64>(),
        list.len()
    );
    Ok(())
}

fn release(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let at = take_all(&mut args, "--at")?;
    let txn = take(&mut args, "--txn")?.ok_or("--txn <id> is required")?;
    let out = take(&mut args, "--plan-out")?;
    finish(&args)?;
    let plan = transform::plan_release_at(ctx, &txn, &at)?;
    if let Some(out) = &out {
        write_new(out, &engine::plan_bytes(&plan))?;
    }
    for e in &plan.effects {
        println!("  effect: {e}");
    }
    println!("Plan digest: {}", transform::plan_digest(&plan));
    Ok(())
}

fn undo(ctx: &Context<'_>, mut args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let txn = take(&mut args, "--txn")?.ok_or("--txn <id> is required")?;
    let out = take(&mut args, "--plan-out")?;
    finish(&args)?;
    let plan = plan_undo(ctx, &txn)?;
    let digest = transform::plan_digest(&plan);
    if let Some(out) = &out {
        write_new(out, &engine::plan_bytes(&plan))?;
    }
    println!("Undo of {txn} is available. Plan digest: {digest}");
    Ok(())
}
