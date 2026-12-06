//! rwr — Ruby structural search and rewrite.

use std::process::ExitCode;

fn main() -> ExitCode {
    // Every thread rwr parses or walks on: the rayon workers and this one.
    if let Err(e) = rayon::ThreadPoolBuilder::new()
        .stack_size(rwr::STACK)
        .build_global()
    {
        eprintln!("rwr: cannot start the workers: {e}");
        return ExitCode::from(2);
    }
    match std::thread::Builder::new()
        .stack_size(rwr::STACK)
        .spawn(rwr::cli::run)
    {
        Ok(run) => run.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
        Err(e) => {
            eprintln!("rwr: cannot start: {e}");
            ExitCode::from(2)
        }
    }
}
