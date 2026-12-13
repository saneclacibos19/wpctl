mod actions;
mod cli;
mod config;
mod daemon;
mod icons;
mod sys;
mod util;

fn main() {
    let paths = util::Paths::new();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        Some("daemon") => daemon::run(&paths),
        Some("supervise") => daemon::supervise(&paths),
        Some(_) => cli::run(&args, &paths),
        None => cli::run(&["status".to_string()], &paths),
    };
    std::process::exit(code);
}
