use std::path::PathBuf;

use clap::{Parser, Subcommand};
use tui_see::look::{self, Options, Source};

/// tui-see: terminal UI vision for agents (numbered objects, lettered zones, and an overlay image).
#[derive(Parser)]
#[command(name = "tui-see", version, arg_required_else_help = true, args_conflicts_with_subcommands = true)]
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
        /// Optional zone letter (e.g. E) or inclusive cell rectangle top,left,bottom,right.
        #[arg(long)]
        region: Option<String>,
        /// Write an unannotated clean PNG of the viewport (or --region) to this path.
        #[arg(long)]
        clean_out: Option<PathBuf>,
    },
    /// Capture regional clean pixels and grade a UI suspicion with the calibrated decider model.
    #[command(group(clap::ArgGroup::new("decide_source").required(true).args(["image", "active_window", "capture_argv"])))]
    Decide {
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
        /// Suspicious region as zone letter (e.g. E) or top,left,bottom,right inclusive cells.
        #[arg(long)]
        region: Option<String>,
        /// Optional peer comparison region as zone letter or top,left,bottom,right inclusive cells.
        #[arg(long)]
        compare_region: Option<String>,
        /// Specific falsifiable anomaly claim to evaluate.
        #[arg(long)]
        claim: String,
        /// Expected clean rendering or behavior.
        #[arg(long)]
        expected: Option<String>,
        /// Interaction sequence preceding the capture.
        #[arg(long)]
        trace: Option<String>,
        /// Decider model override (default: liquid/d1.3-ultra on OpenRouter, local-vlm on local).
        #[arg(long)]
        model: Option<String>,
        /// Decider endpoint URL or "local" (http://127.0.0.1:8080/v1/chat/completions). Defaults to OpenRouter Decisions API.
        #[arg(long)]
        endpoint: Option<String>,
        /// Root directory where evidence bundles are stored.
        #[arg(long)]
        bundle_dir: Option<PathBuf>,
        /// Print JSON outcome instead of compact summary text.
        #[arg(long)]
        json: bool,
    },
    /// Run the MCP server on stdio (screenshot vision and owned terminal streams).
    Mcp,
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
                "tui-see": { "command": executable, "args": ["mcp"] }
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
            tui_see::stream::run(&program, cols, rows, stop, |event, _| {
                serde_json::to_writer(&mut out, &event).map_err(|e| e.to_string())?;
                out.write_all(b"\n").and_then(|_| out.flush()).map_err(|e| e.to_string())
            })
        }
        Cmd::Look { image, active_window, capture_argv, cols, rows, viewport, zones, max_objects, json, out, overlay, region, clean_out } => {
            let source = if let Some(path) = image {
                Source::Image { path, cols, rows, viewport }
            } else if active_window {
                Source::ActiveWindow { cols, rows, viewport }
            } else {
                Source::CaptureCommand { argv: capture_argv, cols, rows }
            };
            let parsed_zones = look::parse_zones(&zones)?;
            let parsed_region = region.as_deref().map(tui_see::region::Region::parse_cli).transpose()?;
            if let Some(clean_path) = clean_out {
                let canvas = tui_see::decide::capture_clean_source(&source)?;
                let rect = match &parsed_region {
                    Some(r) => r.resolve(canvas.rows, canvas.cols, parsed_zones)?,
                    None => [0, 0, canvas.rows.saturating_sub(1), canvas.cols.saturating_sub(1)],
                };
                let cropped = tui_see::render::crop_clean_region(&canvas.image, canvas.cols, canvas.rows, rect, None);
                let png = tui_see::decide::encode_png(&cropped)?;
                std::fs::write(&clean_path, png).map_err(|e| format!("cannot write {}: {e}", clean_path.display()))?;
            }
            let l = look::look_region(&Options { source, zones: parsed_zones, max_objects, overlay: overlay || out.is_some() }, parsed_region.as_ref())?;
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
        Cmd::Decide { image, active_window, capture_argv, cols, rows, viewport, zones, region, compare_region, claim, expected, trace, model, endpoint, bundle_dir, json } => {
            let source = if let Some(path) = image {
                Source::Image { path, cols, rows, viewport }
            } else if active_window {
                Source::ActiveWindow { cols, rows, viewport }
            } else {
                Source::CaptureCommand { argv: capture_argv, cols, rows }
            };
            let parsed_zones = look::parse_zones(&zones)?;
            let parsed_region = region.as_deref().map(tui_see::region::Region::parse_cli).transpose()?;
            let parsed_compare = compare_region.as_deref().map(tui_see::region::Region::parse_cli).transpose()?;
            let canvas = tui_see::decide::capture_clean_source(&source)?;
            let looked = look::look_region(&Options { source, zones: parsed_zones, max_objects: look::DEFAULT_MAX_OBJECTS, overlay: true }, parsed_region.as_ref()).ok();
            let outcome = tui_see::decide::evaluate_canvas(&canvas, looked.as_ref(), &tui_see::decide::DecideInput {
                claim,
                expected,
                interaction_trace: trace,
                region: parsed_region,
                compare_region: parsed_compare,
                zones: parsed_zones,
                model,
                endpoint,
                bundle_dir,
            })?;
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome).map_err(|e| e.to_string())?);
            } else {
                println!("{}", tui_see::decide::format_outcome_text(&outcome));
            }
            Ok(())
        }
        Cmd::Mcp => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?
            .block_on(tui_see::mcp::serve()),
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;

    #[test]
    fn look_requires_a_screenshot_and_dimensions() {
        let args = ["tui-see", "look", "--image", "shot.png", "--cols", "80", "--rows", "24"];
        match Cli::try_parse_from(args).unwrap().cmd.unwrap() {
            Cmd::Look { image, cols, rows, overlay, .. } => {
                assert_eq!(image, Some(PathBuf::from("shot.png")));
                assert_eq!((cols, rows), (80, 24));
                assert!(!overlay);
            }
            _ => panic!("wrong command"),
        }
        assert!(Cli::try_parse_from(["tui-see", "look"]).is_err());
        assert!(Cli::try_parse_from(["tui-see", "look", "--image", "shot.png"]).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--pane", "1"])).is_err());
        assert!(Cli::try_parse_from(args.into_iter().chain(["--session", "old"])).is_err());
    }
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("tui-see: {e}");
        std::process::exit(1);
    }
}
