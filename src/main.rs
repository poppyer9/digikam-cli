use std::io::IsTerminal;

fn main() {
    let stderr_is_tty = std::io::stderr().is_terminal();
    let code = digikam_cli::run_with_tty(
        std::env::args_os(),
        std::io::stdin().lock(),
        std::io::stdout().lock(),
        std::io::stderr().lock(),
        stderr_is_tty,
    );
    std::process::exit(code);
}
