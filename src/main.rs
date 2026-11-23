use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tuisee::frames;
use tuisee::look::{self, Options, Source};

/// Tuisee: terminal UI vision for agents (numbered objects, lettered zones, and an overlay image).
#[derive(Parser)]
#[command(name = "tuisee", version, arg_required_else_help = true, args_conflicts_with_subcommands = true)]
struct Cli {
    /// Print an MCP client configuration block for this executable and exit.
    #[arg(long)]
    mcp: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run a program under tui-test and print terminal keyframes and deltas as NDJSON.
    Stream {
        #[arg(long, default_value_t = 80)]
        cols: u16,
        #[arg(long, default_value_t = 24)]
        rows: u16,
        /// Program and arguments, following --.
        #[arg(last = true, required = true)]
        program: Vec<String>,
    },
    /// Inspect a running terminal as numbered objects and coordinates.
    #[command(group(clap::ArgGroup::new("look_source").required(true).args(["image", "active_window", "capture_argv"])))]
    Look {
        /// PNG or JPEG screenshot containing a terminal viewport.
        #[arg(long)]
        image: Option<PathBuf>,
        /// Capture the focused terminal window on the current desktop.
        #[arg(long)]
        active_window: bool,
        /// Read viewport rows from this executable and its literal arguments. Put this option last.
        #[arg(long = "capture-command", num_args = 1.., allow_hyphen_values = true, conflicts_with = "viewport")]
        capture_argv: Vec<String>,
        /// Terminal columns.
        #[arg(long)]
        cols: usize,
        /// Terminal rows.
        #[arg(long)]
        rows: usize,
        /// Terminal viewport inside the screenshot as x,y,w,h pixels; detected when absent.
        #[arg(long)]
        viewport: Option<String>,
        /// Zone grid, rows x cols.
        #[arg(long, default_value = "3x4")]
        zones: String,
        #[arg(long, default_value_t = look::DEFAULT_MAX_OBJECTS)]
        max_objects: usize,
        /// Print JSON instead of the text list.
        #[arg(long)]
        json: bool,
        /// Also copy the overlay PNG here (implies --overlay).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Render the overlay PNG and write it under the runtime dir; without it no file is written.
        #[arg(long)]
        overlay: bool,
    },
    /// Run the MCP server on stdio (screenshot vision and owned terminal streams).
    Mcp,
    /// Convert saved viewport rows (JSONL) to timestamped frames (NDJSON).
    Frames {
        /// JSONL objects with viewport string rows, or arrays of row strings.
        #[arg(long, required_unless_present="record", conflicts_with="record", requires="cols")]
        from_jsonl: Option<PathBuf>,
        /// Record the program following -- in an owned terminal.
        #[arg(long, requires="program")]
        record: bool,
        #[arg(last=true, requires="record")]
        program: Vec<String>,
        #[arg(long, requires="record")]
        oracle: Option<PathBuf>,
        #[arg(long, default_value_t=4500)]
        duration_ms: u64,
        /// Terminal width in cells. Recording defaults to 100.
        #[arg(long)]
        cols: Option<u16>,
        /// Terminal height (defaults to the first event's row count).
        #[arg(long)]
        rows: Option<u16>,
        /// Synthetic spacing between converted frames, in milliseconds.
        #[arg(long, default_value_t = 80)]
        dt_ms: u64,
        /// Header name.
        #[arg(long, default_value = "recording")]
        name: String,
        /// Header note.
        #[arg(long, default_value = "")]
        note: String,
        #[arg(long)]
        out: PathBuf,
    },
    /// Watch a program through the live entrant engine and optionally save its frames.
    Watch {
        #[arg(last=true, required=true)]
        program: Vec<String>,
        #[arg(long, default_value_t=100)]
        cols: u16,
        #[arg(long, default_value_t=30)]
        rows: u16,
        #[arg(long)]
        record: Option<PathBuf>,
        #[arg(long)]
        oracle: Option<PathBuf>,
        #[arg(long)]
        duration_ms: Option<u64>,
        #[arg(long, default_value="entrants")]
        entrants: PathBuf,
        #[arg(long, default_value="")]
        combo: String,
        #[arg(long, default_value_t=1)]
        seed: u64,
        #[arg(long)]
        json: bool,
    },
    /// Replay one frames file through one combination of entrants and print the deliveries.
    Run {
        /// Frames file (NDJSON, entrant spec section 4.1 frames with a header line).
        #[arg(long)]
        frames: PathBuf,
        /// Directory holding entrants as <slot>/<name>/entrant.json.
        #[arg(long, default_value = "entrants")]
        entrants: PathBuf,
        /// Combination, for example "decide=quiet(quiet_ms=200,cap_ms=1000) separate=looping"; omitted slots are null.
        #[arg(long, default_value = "")]
        combo: String,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Print each delivery's text.
        #[arg(long)]
        text: bool,
        /// Write the full report as JSON here.
        #[arg(long)]
        json: Option<PathBuf>,
    },
    /// Replay every recording through every combination, twice, score against oracles, write a scoreboard.
    Gauntlet {
        /// Directory of <name>.frames.ndjson (+ optional <name>.oracle.ndjson).
        #[arg(long)]
        recordings: PathBuf,
        #[arg(long, default_value = "entrants")]
        entrants: PathBuf,
        /// A file with one combination per line, or combinations separated by ';'.
        #[arg(long)]
        combos: String,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Parallel runs.
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Output directory for report.json and scoreboard.md.
        #[arg(long, default_value = "gauntlet-out")]
        out: PathBuf,
    },
}

fn cancellation() -> &'static std::sync::atomic::AtomicBool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STOP: AtomicBool = AtomicBool::new(false);
    extern "C" fn stop(_: libc::c_int) { STOP.store(true, Ordering::Relaxed); }
    // This command owns the foreground capture. Allow its session to close on interruption.
    unsafe {
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    &STOP
}

fn run(cli: Cli) -> Result<(), String> {
    if cli.mcp {
        let executable = std::env::current_exe().map_err(|e| format!("cannot locate this executable: {e}"))?;
        let config = serde_json::json!({
            "mcpServers": {
                "tuisee": { "command": executable, "args": ["mcp"] }
            }
        });
        println!("{}", serde_json::to_string_pretty(&config).map_err(|e| e.to_string())?);
        return Ok(());
    }
    match cli.cmd.ok_or("give a command or --mcp")? {
        Cmd::Stream { cols, rows, program } => {
            use std::io::Write;
            let stop = cancellation();
            let mut out = std::io::stdout().lock();
            tuisee::stream::run(&program, cols, rows, stop, |event, _| {
                serde_json::to_writer(&mut out, &event).map_err(|e| e.to_string())?;
                out.write_all(b"\n").and_then(|_| out.flush()).map_err(|e| e.to_string())
            })
        }
        Cmd::Look { image, active_window, capture_argv, cols, rows, viewport, zones, max_objects, json, out, overlay } => {
            let source = if let Some(path) = image {
                Source::Image { path, cols, rows, viewport }
            } else if active_window {
                Source::ActiveWindow { cols, rows, viewport }
            } else {
                Source::CaptureCommand { argv: capture_argv, cols, rows }
            };
            let l = look::look(&Options { source, zones: look::parse_zones(&zones)?, max_objects, overlay: overlay || out.is_some() })?;
            if let Some(out) = out {
                std::fs::write(&out, &l.png).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&l.json).unwrap());
            } else {
                print!("{}", l.text);
            }
            Ok(())
        }
        Cmd::Mcp => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(tuisee::mcp::serve()),
        Cmd::Frames { from_jsonl, record, program, duration_ms, oracle, cols, rows, dt_ms, name, note, out } => {
            use std::io::Write;
            if cols == Some(0) || rows == Some(0) { return Err("terminal dimensions must be positive".into()); }
            if record {
                tuisee::stream::validate(&program, cols.unwrap_or(100), rows.unwrap_or(30))?;
            }
            let dt_ns = dt_ms.checked_mul(1_000_000).filter(|n| *n>0).ok_or("invalid frame spacing")?;
            let mut w = std::io::BufWriter::new(std::fs::File::create(&out).map_err(|e| e.to_string())?);
            let n = if record {
                let (cols, rows) = (cols.unwrap_or(100), rows.unwrap_or(30));
                writeln!(w,"{}",frames::header(&name, cols.into(), rows.into(), "tuisee-record", &note)).map_err(|e| e.to_string())?;
                let mut seq = 0;
                frames::capture(&program, cols, rows, Some(std::time::Duration::from_millis(duration_ms)), oracle.as_deref(), cancellation(), |screen,t| {
                    if let Some(screen) = screen {
                        writeln!(w,"{}",frames::frame(&screen, seq,t,None,true)).map_err(|e| e.to_string())?;
                        seq += 1;
                    }
                    Ok(())
                })?;
                seq as usize
            } else {
                frames::convert_jsonl(&from_jsonl.ok_or("supply --from-jsonl")?, &mut w, &frames::Convert {
                    cols: cols.ok_or("supply --cols")?.into(), rows: rows.map(usize::from), dt_ns, name: &name, note: &note,
                })?
            };
            w.flush().map_err(|e| e.to_string())?;
            eprintln!("{n} frames -> {}",out.display());
            Ok(())
        }
        Cmd::Watch { program,cols,rows,oracle,duration_ms,record,entrants,combo,seed,json } => {
            use tuisee::watch::{combo as cb, live, replay};
            let scratch = std::env::temp_dir().join(format!("tuisee-watch-{}", std::process::id()));
            let slots = cb::load(&combo, &entrants, &scratch)?;
            let opts = live::LiveOptions {program:&program,cols,rows,oracle:oracle.as_deref(),duration:duration_ms.map(std::time::Duration::from_millis),record:record.as_deref(),seed};
            let result = live::watch(slots, &opts, cancellation(), |d| {
                if json { println!("{}",serde_json::json!(d)); } else { println!("{}",d.text); }
            });
            let _ = std::fs::remove_dir_all(&scratch);
            let (engine, frame_count) = result?;
            let recording = replay::Recording {header:serde_json::Value::Null,name:engine.pane.clone(),cols:cols.into(),rows:rows.into(),theme:serde_json::Value::Null,events:Vec::new()};
            let mut report = replay::report(&recording, &engine);
            report["frames"] = serde_json::json!(frame_count);
            eprintln!("{}", replay::summary(&report));
            Ok(())
        }
        Cmd::Run { frames: path, entrants, combo, seed, text, json } => {
            use tuisee::watch::{combo as cb, replay};
            let rec = replay::Recording::load(&path)?;
            let scratch = std::env::temp_dir().join(format!("tuisee-run-{}", std::process::id()));
            let slots = cb::load(&combo, &entrants, &scratch)?;
            let engine = replay::run(&rec, slots, seed)?;
            let report = replay::report(&rec, &engine);
            println!("{}", replay::summary(&report));
            if text {
                for d in &engine.deliveries {
                    println!("--- t={:.3}s\n{}", d.t as f64 / 1e9, d.text);
                }
            }
            if let Some(p) = json {
                std::fs::write(&p, serde_json::to_string_pretty(&report).unwrap()).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
            }
            let _ = std::fs::remove_dir_all(&scratch);
            Ok(())
        }
        Cmd::Gauntlet { recordings, entrants, combos, seed, jobs, out } => {
            use tuisee::watch::gauntlet;
            let recs = gauntlet::find_recordings(&recordings)?;
            if recs.is_empty() {
                return Err(format!("no *.frames.ndjson in {}", recordings.display()));
            }
            let combos = gauntlet::parse_combos(&combos)?;
            let scratch = std::env::temp_dir().join(format!("tuisee-gauntlet-{}", std::process::id()));
            let jobs = jobs.max(1);
            let tasks: Vec<(usize, usize)> = (0..recs.len()).flat_map(|r| (0..combos.len()).map(move |c| (r, c))).collect();
            let next = std::sync::atomic::AtomicUsize::new(0);
            let results = std::sync::Mutex::new(Vec::new());
            std::thread::scope(|sc| {
                for w in 0..jobs {
                    let (recs, combos, scratch, tasks, next, results, entrants) = (&recs, &combos, &scratch, &tasks, &next, &results, &entrants);
                    sc.spawn(move || loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let Some(&(r, c)) = tasks.get(i) else { break };
                        let res = gauntlet::run_one(&recs[r], &combos[c], entrants, &scratch.join(format!("w{w}-{i}")), seed);
                        eprintln!("{} × {}: {}", res.recording, res.combo, res.error.clone().unwrap_or_else(|| format!("deliveries={} violations={} det={}", res.report["deliveries"], res.report["violations"], res.deterministic)));
                        results.lock().unwrap().push((i, res));
                    });
                }
            });
            let mut results = results.into_inner().unwrap();
            results.sort_by_key(|(i, _)| *i);
            let results: Vec<_> = results.into_iter().map(|(_, r)| r).collect();
            std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
            let report: Vec<serde_json::Value> = results.iter().map(|r| serde_json::json!({"recording": r.recording, "combo": r.combo, "error": r.error, "deterministic": r.deterministic, "report": r.report})).collect();
            std::fs::write(out.join("report.json"), serde_json::to_string_pretty(&report).unwrap()).map_err(|e| e.to_string())?;
            let md = gauntlet::scoreboard(&results);
            std::fs::write(out.join("scoreboard.md"), &md).map_err(|e| e.to_string())?;
            print!("{md}");
            let _ = std::fs::remove_dir_all(&scratch);
            Ok(())
        }
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn look_requires_a_screenshot_and_dimensions() {
        let args = ["tuisee", "look", "--image", "shot.png", "--cols", "80", "--rows", "24"];
        match Cli::try_parse_from(args).unwrap().cmd.unwrap() {
            Cmd::Look { image, cols, rows, overlay, .. } => {
                assert_eq!(image, Some(PathBuf::from("shot.png")));
                assert_eq!((cols, rows), (80, 24));
                assert!(!overlay);
            }
            _ => panic!("wrong command"),
        }
        assert!(Cli::try_parse_from(["tuisee", "look"]).is_err());
        assert!(Cli::try_parse_from(["tuisee", "look", "--image", "shot.png"]).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--pane", "1"])).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--session", "old"])).is_err());
    }

    #[test]
    fn frames_accept_generic_jsonl_without_launching_a_program() {
        match Cli::try_parse_from(["tuisee", "frames", "--from-jsonl", "rows.jsonl", "--cols", "80", "--out", "frames.ndjson"]).unwrap().cmd.unwrap() {
            Cmd::Frames { from_jsonl, cols, rows, dt_ms, .. } => {
                assert_eq!(from_jsonl, Some(PathBuf::from("rows.jsonl")));
                assert_eq!(cols, Some(80));
                assert!(rows.is_none());
                assert_eq!(dt_ms, 80);
            }
            _ => panic!("wrong command"),
        }
    }
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("tuisee: {e}");
        std::process::exit(1);
    }
}
