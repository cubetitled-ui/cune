use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "--version" || a == "-V") || args.get(1).map(String::as_str) == Some("version") {
        println!("cunec {} (language edition {})", cunec::release_label(), cunec::LANGUAGE_EDITION);
        return;
    }
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") || args.get(1).map(String::as_str) == Some("help") {
        println!(
            "cunec {} (language edition {})\nusage: cunec <emit-ll|build|run> <input.cn> [-o out] [-- args...]",
            cunec::release_label(),
            cunec::LANGUAGE_EDITION
        );
        return;
    }
    if args.len() < 3 {
        eprintln!("usage: cunec <emit-ll|build|run> <input.cn> [-o out] [-- args...]");
        std::process::exit(2);
    }
    let cmd = args[1].as_str();
    let input = PathBuf::from(&args[2]);
    let source = match fs::read_to_string(&input) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error reading {}: {e}", input.display());
            std::process::exit(1);
        }
    };

    let ir = match cunec::compile_to_llvm_ir_with_base(&source, input.parent()) {
        Ok(ll) => ll,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    match cmd {
        "emit-ll" => print!("{ir}"),
        "build" | "run" => {
            let out_bin = if let Some(pos) = args.iter().position(|a| a == "-o") {
                match args.get(pos + 1) {
                    Some(p) => PathBuf::from(p),
                    None => {
                        eprintln!("error: missing output path after -o");
                        std::process::exit(2);
                    }
                }
            } else {
                input.with_extension("")
            };
            if let Err(e) = cunec::build_native_from_ir(&ir, &out_bin, "O3") {
                eprintln!("{e}");
                std::process::exit(1);
            }
            if cmd == "run" {
                let run_args: Vec<&String> = args
                    .iter()
                    .position(|a| a == "--")
                    .map(|p| args[p + 1..].iter().collect())
                    .unwrap_or_default();
                let exec_path = if out_bin.to_string_lossy().contains('/') {
                    out_bin.clone()
                } else {
                    PathBuf::from(".").join(&out_bin)
                };
                let run_status = Command::new(&exec_path)
                    .args(run_args)
                    .status()
                    .expect("failed to run binary");
                std::process::exit(run_status.code().unwrap_or(1));
            }
        }
        other => {
            eprintln!("unknown command: {other}");
            std::process::exit(2);
        }
    }
}
