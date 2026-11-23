use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tuisee::frames;
use tuisee::look::{self, Options, Source};
use tuisee::zellij;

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
    /// Read a Zellij pane (exact text) or a screenshot (shapes only) as numbered objects.
    Look {
        /// Zellij pane id, for example terminal_3 or 3.
        #[arg(long, conflicts_with = "image")]
        pane: Option<String>,
        /// Zellij session; default the current one.
        #[arg(long)]
        session: Option<String>,
        /// PNG screenshot of exactly one terminal viewport.
        #[arg(long, requires_all = ["cols", "rows"])]
        image: Option<PathBuf>,
        /// Terminal columns in the screenshot.
        #[arg(long)]
        cols: Option<usize>,
        /// Terminal rows in the screenshot.
        #[arg(long)]
        rows: Option<usize>,
        /// Terminal viewport inside the screenshot as x,y,w,h pixels; detected when absent.
        #[arg(long, requires = "image")]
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
    /// Stateful box interiors, marker IDs/motion/wall distances and cell overwrites.
    Grid {
        #[arg(long)]
        pane: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Capture a 5 Hz rate-limited cropped PNG image-delta and sub-window velocity report for a live pane.
    Delta {
        /// Zellij pane id, for example terminal_3 or 3.
        #[arg(long)]
        pane: String,
        /// Zellij session; default the current one.
        #[arg(long)]
        session: Option<String>,
        /// Minimum delivery interval in milliseconds (rate floor, default 200 ms = 5 Hz ceiling).
        #[arg(long, default_value_t = tuisee::delta::DEFAULT_MIN_DELIVERY_MS)]
        min_delivery_ms: u64,
        /// Force a full-screen keyframe instead of a cropped delta.
        #[arg(long)]
        keyframe: bool,
        /// Print JSON instead of the text summary.
        #[arg(long)]
        json: bool,
        /// Also copy the delta/keyframe PNG here (when image_bytes > 0; implies --overlay).
        #[arg(long)]
        out: Option<PathBuf>,
        /// Write the delta/keyframe PNG under the runtime dir and report its path; without it no file is written.
        #[arg(long)]
        overlay: bool,
    },
    /// Opt-in bounded axis steering with logged wall/avoid guards.
    Steer {
        #[arg(long)]
        pane: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long, requires = "col")]
        row: Option<usize>,
        #[arg(long, requires = "row")]
        col: Option<usize>,
        #[arg(long)]
        avoid_glyph: Vec<String>,
        #[arg(long)]
        safe_hold: bool,
        /// Maximum retained heading age before safe-hold refuses.
        #[arg(long, default_value_t = 5000)]
        max_stale_ms: u64,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// Persistent opt-in wall/avoid reflex with bounded lifetime.
    Guard {
        #[arg(long)]
        pane: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        avoid_glyph: Vec<String>,
        #[arg(long, default_value_t = 60000)]
        ttl_ms: u64,
        #[arg(long, default_value_t = 64)]
        max_actions: u64,
        #[arg(long, default_value_t = 5000)]
        max_stale_ms: u64,
        #[arg(long, conflicts_with = "stop")]
        status: bool,
        #[arg(long)]
        stop: bool,
        #[arg(long, hide = true)]
        daemon: bool,
    },
    /// Navigate with observed chip feedback; never fire the key on a refusal.
    ActAt {
        #[arg(long)]
        pane: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        row: usize,
        #[arg(long)]
        col: usize,
        #[arg(long)]
        key: Option<String>,
        #[arg(long, requires = "from_col")]
        from_row: Option<usize>,
        #[arg(long, requires = "from_row")]
        from_col: Option<usize>,
        #[arg(long)]
        step_row: Option<usize>,
        #[arg(long)]
        step_col: Option<usize>,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// List visible Zellij panes (terminal and plugin).
    Panes {
        #[arg(long)]
        session: Option<String>,
        /// Print JSON instead of the text list.
        #[arg(long)]
        json: bool,
    },
    /// Send one input action to an explicit live pane. A dispatch receipt is not proof of effect.
    Input {
        #[arg(long)]
        pane: String,
        #[arg(long)]
        session: Option<String>,
        /// Literal text, without control characters.
        #[arg(long, conflicts_with = "keys")]
        text: Option<String>,
        /// One key name, for example --keys "Down". Observe before the next input.
        #[arg(long, num_args = 1.., conflicts_with = "text")]
        keys: Vec<String>,
    },
    /// Wait for literal visible text, with a bounded deadline. Does not assert settled state.
    Wait {
        #[arg(long)]
        pane: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        contains: String,
        #[arg(long, default_value_t = 3000)]
        timeout_ms: u64,
    },
    /// Run the MCP server on stdio (pane observations, explicit input, and bounded waits).
    Mcp,
    /// Write frames (NDJSON) from a saved Zellij subscribe stream or a live fixture.
    Frames {
        /// Saved `zellij subscribe --format json --ansi` output; frames are spaced by --dt-ms.
        #[arg(long, requires = "cols", conflicts_with = "record")]
        from_zellij_jsonl: Option<PathBuf>,
        /// Run the fixture command given after `--` in an owned throwaway Zellij session and record its pane.
        #[arg(long)]
        record: bool,
        /// Fixture command, after `--`.
        #[arg(last = true, requires = "record")]
        fixture: Vec<String>,
        /// Oracle path given to the fixture as TUISEE_ORACLE (with --record).
        #[arg(long, requires = "record")]
        oracle: Option<PathBuf>,
        /// Recording length in milliseconds (with --record).
        #[arg(long, default_value_t = 4500)]
        duration_ms: u64,
        /// Pane width in cells (required for conversion; defaults to 100 for recording).
        #[arg(long)]
        cols: Option<u16>,
        /// Pane height (first event height for conversion; defaults to 30 for recording).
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
    /// Watch a live Zellij pane (or a spawned fixture) and print deliveries as they happen.
    Watch {
        /// Zellij pane id, for example terminal_3 or 3.
        #[arg(long)]
        pane: Option<String>,
        #[arg(long)]
        session: Option<String>,
        /// Instead of a pane: run this fixture command (after `--`) in an owned throwaway session.
        #[arg(last = true)]
        fixture: Vec<String>,
        /// Oracle path given to the fixture as TUISEE_ORACLE.
        #[arg(long)]
        oracle: Option<PathBuf>,
        /// Stop after this many milliseconds; default: when the pane closes.
        #[arg(long)]
        duration_ms: Option<u64>,
        /// Also write a frames file of everything seen.
        #[arg(long)]
        record: Option<PathBuf>,
        #[arg(long, default_value = "entrants")]
        entrants: PathBuf,
        #[arg(long, default_value = "")]
        combo: String,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// One JSON object per delivery instead of text.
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
            use std::sync::atomic::{AtomicBool, Ordering};
            static STOP: AtomicBool = AtomicBool::new(false);
            extern "C" fn stop(_: libc::c_int) { STOP.store(true, Ordering::Relaxed); }
            // This command owns the foreground capture. Allow its session to close on interruption.
            unsafe {
                libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
                libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
            }
            let mut out = std::io::stdout().lock();
            tuisee::stream::run(&program, cols, rows, &STOP, |event, _| {
                serde_json::to_writer(&mut out, &event).map_err(|e| e.to_string())?;
                out.write_all(b"\n").and_then(|_| out.flush()).map_err(|e| e.to_string())
            })
        }
        Cmd::Look { pane, session, image, cols, rows, viewport, zones, max_objects, json, out, overlay } => {
            let source = match (pane, image) {
                (Some(pane), None) => Source::Pane { session, pane },
                (None, Some(path)) => Source::Image { path, cols: cols.unwrap_or(0), rows: rows.unwrap_or(0), viewport },
                _ => return Err("give --pane, or --image with --cols and --rows".into()),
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
        Cmd::Grid { pane, session, json: _ } => {
            println!("{}", serde_json::to_string_pretty(&tuisee::eye::observe(session.as_deref(), &pane)?).unwrap());
            Ok(())
        }
        Cmd::Delta { pane, session, min_delivery_ms, keyframe, json, out, overlay } => {
            let d = tuisee::delta::observe_delta(&tuisee::delta::DeltaOptions {
                session,
                pane,
                min_delivery_ms,
                force_keyframe: keyframe,
                overlay: overlay || out.is_some(),
            })?;
            if let Some(out) = out {
                if !d.png.is_empty() {
                    std::fs::write(&out, &d.png).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
                }
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&d.json).unwrap());
            } else {
                print!("{}", d.text);
            }
            Ok(())
        }
        Cmd::Guard { pane, session, avoid_glyph, ttl_ms, max_actions, max_stale_ms, status, stop, daemon } => {
            let v=tuisee::guard::run(session.as_deref(), &pane, &avoid_glyph, ttl_ms, max_actions, max_stale_ms, status, stop, daemon)?;
            println!("{v}");
            if v["stage"]=="refused" { Err("guard refused".into()) } else { Ok(()) }
        }
        Cmd::Steer { pane, session, row, col, avoid_glyph, safe_hold, timeout_ms, max_stale_ms } => {
            let value = tuisee::steer::steer(session.as_deref(), &pane, row.zip(col).map(|(r,c)| [r,c]), &avoid_glyph, safe_hold, timeout_ms, max_stale_ms)?;
            println!("{value}");
            if value["stage"] == "refused" { Err("steer refused; inspect action log".into()) } else { Ok(()) }
        }
        Cmd::ActAt { pane, session, row, col, key, from_row, from_col, step_row, step_col, timeout_ms } => {
            let result = tuisee::act_at::act_at(session.as_deref(), &pane, row, col, key.as_deref(), from_row.zip(from_col).map(|(r,c)| [r,c]), step_row, step_col, timeout_ms)?;
            println!("{result}");
            if result["reason"].is_string() { Err("act-at refused; key not fired".into()) } else { Ok(()) }
        }
        Cmd::Panes { session, json } => {
            let panes = zellij::panes(session.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&panes).unwrap());
            } else {
                for p in panes {
                    let me = if p.is_self { " [this process]" } else { "" };
                    println!("{}  {}x{}  {:?}  tab {:?}{me}", p.id, p.cols, p.rows, p.title, p.tab);
                }
            }
            Ok(())
        }
        Cmd::Input { pane, session, text, keys } => {
            let receipt = tuisee::interact::input(session.as_deref(), &pane, &keys, text.as_deref())?;
            println!("{receipt}");
            Ok(())
        }
        Cmd::Wait { pane, session, contains, timeout_ms } => {
            let result = tuisee::interact::wait(session.as_deref(), &pane, &contains, timeout_ms)?;
            println!("{result}");
            if result["matched"] == true { Ok(()) } else { Err("visible-text deadline elapsed".into()) }
        }
        Cmd::Mcp => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(tuisee::mcp::serve()),
        Cmd::Frames { from_zellij_jsonl, record, fixture, oracle, duration_ms, cols, rows, dt_ms, name, note, out } => {
            if from_zellij_jsonl.is_none() && (!record || fixture.is_empty()) {
                return Err("give --from-zellij-jsonl PATH --cols N, or --record -- CMD...".into());
            }
            if cols == Some(0) || rows == Some(0) {
                return Err("frame dimensions must be greater than zero".into());
            }
            let dt_ns = dt_ms.checked_mul(1_000_000).filter(|n| *n > 0)
                .ok_or("--dt-ms must be positive and fit in nanoseconds")?;
            let file = std::fs::File::create(&out).map_err(|e| format!("cannot write {}: {e}", out.display()))?;
            let mut w = std::io::BufWriter::new(file);
            let n = match from_zellij_jsonl {
                Some(input) => frames::convert_zellij_jsonl(&input, &mut w, &frames::Convert {
                    cols: usize::from(cols.ok_or("conversion requires --cols")?), rows: rows.map(usize::from),
                    dt_ns, name: &name, note: &note,
                })?,
                None => {
                    let size = Some((cols.unwrap_or(frames::FIXTURE_SIZE.0), rows.unwrap_or(frames::FIXTURE_SIZE.1)));
                    frames::record(&mut w, &frames::Record { fixture, size, duration: std::time::Duration::from_millis(duration_ms), name: &name, note: &note, oracle: oracle.as_deref() })?
                }
            };
            use std::io::Write as _;
            w.flush().map_err(|e| e.to_string())?;
            eprintln!("{n} frames -> {}", out.display());
            Ok(())
        }
        Cmd::Watch { pane, session, fixture, oracle, duration_ms, record, entrants, combo, seed, json } => {
            use tuisee::watch::{combo as cb, live, replay};
            let scratch = std::env::temp_dir().join(format!("tuisee-watch-{}", std::process::id()));
            let slots = cb::load(&combo, &entrants, &scratch)?;
            let opts = live::LiveOptions {
                session: session.as_deref(),
                pane: pane.as_deref(),
                fixture: if fixture.is_empty() { None } else { Some(&fixture) },
                oracle: oracle.as_deref(),
                duration: duration_ms.map(std::time::Duration::from_millis),
                record: record.as_deref(),
                seed,
            };
            let engine = live::watch(slots, &opts, |d| {
                if json {
                    println!("{}", live::delivery_json(d));
                } else {
                    println!("{}\n", d.text);
                }
            })?;
            let rec_stub = replay::Recording { header: serde_json::Value::Null, name: engine.pane.clone(), cols: 0, rows: 0, theme: serde_json::Value::Null, events: Vec::new() };
            eprintln!("{}", replay::summary(&replay::report(&rec_stub, &engine)));
            let _ = std::fs::remove_dir_all(&scratch);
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
    fn guard_defaults_and_conflicts() {
        match Cli::try_parse_from(["tuisee","guard","--pane","terminal_1"]).unwrap().cmd.unwrap() {
            Cmd::Guard { ttl_ms,max_actions,max_stale_ms,status,stop,daemon,.. } => {
                assert_eq!((ttl_ms,max_actions,max_stale_ms),(60000,64,5000));
                assert!(!status && !stop && !daemon);
            }, _=>panic!("wrong command")
        }
        assert!(Cli::try_parse_from(["tuisee","guard","--pane","1","--status","--stop"]).is_err());
    }
    #[test]
    fn delta_cli_defaults() {
        match Cli::try_parse_from(["tuisee", "delta", "--pane", "terminal_3"]).unwrap().cmd.unwrap() {
            Cmd::Delta { pane, session, min_delivery_ms, keyframe, json, out, overlay } => {
                assert!(!overlay);
                assert_eq!(pane, "terminal_3");
                assert!(session.is_none());
                assert_eq!(min_delivery_ms, 200);
                assert!(!keyframe && !json && out.is_none());
            }
            _ => panic!("wrong command"),
        }
    }
    #[test]
    fn panes_cli_json_flag() {
        match Cli::try_parse_from(["tuisee", "panes", "--json"]).unwrap().cmd.unwrap() {
            Cmd::Panes { session, json } => {
                assert!(session.is_none());
                assert!(json);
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
