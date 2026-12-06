//! rwr — Ruby structural search and rewrite.

use std::process::ExitCode;

fn main() -> ExitCode {
    // A reader that stops early (`rwr find ... | head`) ends rwr the way it ends
    // `cat`, rather than `println!` panicking: Rust starts every program
    // ignoring SIGPIPE, so a write would fail instead.
    // SAFETY: called first, before any thread exists; SIG_DFL is a plain value.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    // The kernel may hand that SIGPIPE to an idle worker, and the writing
    // thread can see EPIPE and panic before the process dies: end it the same way.
    #[cfg(unix)]
    {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let message = info.payload().downcast_ref::<String>();
            let epipe = format!("(os error {})", libc::EPIPE);
            if message.is_some_and(|m| m.starts_with("failed printing to") && m.ends_with(&epipe)) {
                // SAFETY: restores the default action and raises it on this thread.
                unsafe {
                    libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                    libc::raise(libc::SIGPIPE);
                }
            }
            report(info);
        }));
    }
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
