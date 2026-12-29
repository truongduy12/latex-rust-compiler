#![forbid(unsafe_code)]
//! `lrc` CLI entrypoint (`open`, `build`, `bench`, `check`).

use std::path::PathBuf;
use std::process::ExitCode;

use tex_engine::{BuildMode, BuildOrchestrator};
use tex_server::http::{AppState, bind, serve};
use tex_server::{BackendChoice, run_bench_cli, run_build_cli, run_check_cli, select_backend};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let cmd = args[0].as_str();
    let rest = &args[1..];
    let result = match cmd {
        "check" => cmd_check(rest),
        "build" => cmd_build(rest),
        "bench" => cmd_bench(rest),
        "open" => cmd_open(rest),
        other => Err(format!("unknown subcommand `{other}`")),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            print_usage();
            ExitCode::FAILURE
        }
    }
}

fn cmd_check(args: &[String]) -> Result<ExitCode, String> {
    let project = args
        .first()
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let errors = run_check_cli(&project)?;
    Ok(if errors == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn cmd_build(args: &[String]) -> Result<ExitCode, String> {
    let opts = parse_common_opts(args)?;
    run_build_cli(
        &opts.project,
        opts.mode,
        opts.offline,
        opts.backend,
        opts.out_pdf.as_deref(),
    )?;
    Ok(ExitCode::SUCCESS)
}

fn cmd_bench(args: &[String]) -> Result<ExitCode, String> {
    let opts = parse_common_opts(args)?;
    run_bench_cli(&opts.project, opts.offline, opts.backend)?;
    Ok(ExitCode::SUCCESS)
}

fn cmd_open(args: &[String]) -> Result<ExitCode, String> {
    let opts = parse_common_opts(args)?;
    let backend = select_backend(opts.backend)?;
    let orch =
        BuildOrchestrator::new(&opts.project, backend, opts.offline).map_err(|e| e.to_string())?;
    let backend_name = orch.backend_name();
    let state =
        AppState::new(opts.project.clone(), opts.web_dir, orch).map_err(|e| e.to_string())?;
    let listener = bind("127.0.0.1", opts.port).map_err(|e| e.to_string())?;
    println!(
        "lrc open: http://127.0.0.1:{} (project={}, backend={}, offline={})",
        opts.port,
        opts.project.display(),
        backend_name,
        opts.offline
    );
    serve(&listener, &state);
    Ok(ExitCode::SUCCESS)
}

struct CliOpts {
    project: PathBuf,
    port: u16,
    offline: bool,
    mode: BuildMode,
    backend: BackendChoice,
    out_pdf: Option<PathBuf>,
    web_dir: Option<PathBuf>,
}

fn parse_common_opts(args: &[String]) -> Result<CliOpts, String> {
    let mut opts = CliOpts {
        project: PathBuf::from("."),
        port: 4173,
        offline: true,
        mode: BuildMode::Auto,
        backend: BackendChoice::Auto,
        out_pdf: None,
        web_dir: None,
    };
    let mut i = 0;
    let mut got_project = false;
    while i < args.len() {
        match args[i].as_str() {
            "--offline" => opts.offline = true,
            "--online" => opts.offline = false,
            "--port" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --port".to_string())?;
                opts.port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("invalid port `{raw}`"))?;
            }
            "--mode" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --mode".to_string())?;
                opts.mode = match raw.as_str() {
                    "auto" => BuildMode::Auto,
                    "fast" => BuildMode::Fast,
                    "full" => BuildMode::Full,
                    other => {
                        return Err(format!("invalid mode `{other}` (expected auto|fast|full)"));
                    }
                };
            }
            "--backend" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --backend".to_string())?;
                opts.backend = match raw.as_str() {
                    "auto" => BackendChoice::Auto,
                    "mock" => BackendChoice::Mock,
                    "system" => BackendChoice::System,
                    other => {
                        return Err(format!(
                            "invalid backend `{other}` (expected auto|mock|system)"
                        ));
                    }
                };
            }
            "--out" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --out".to_string())?;
                opts.out_pdf = Some(PathBuf::from(raw));
            }
            "--web-dir" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "missing value for --web-dir".to_string())?;
                opts.web_dir = Some(PathBuf::from(raw));
            }
            flag if flag.starts_with("--") => return Err(format!("unknown flag `{flag}`")),
            positional => {
                if got_project {
                    return Err(format!("unexpected positional argument `{positional}`"));
                }
                opts.project = PathBuf::from(positional);
                got_project = true;
            }
        }
        i += 1;
    }
    Ok(opts)
}

fn print_usage() {
    println!(
        "lrc — latex-rust-compiler (Swiss Minimalist Academic LaTeX Studio)\n\
         \n\
         USAGE:\n\
           lrc open  <project_dir> [--port 4173] [--offline|--online] [--backend auto|mock|system] [--web-dir <dir>]\n\
           lrc build <project_dir> [--mode auto|fast|full] [--offline|--online] [--backend auto|mock|system] [--out <pdf>]\n\
           lrc bench <project_dir> [--offline|--online] [--backend auto|mock|system]\n\
           lrc check <project_dir>"
    );
}
