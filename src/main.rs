use std::io::Write as _;

use rpatchtrial::docker::DockerCli;

fn main() {
    let output = rpatchtrial::cli::run_args(std::env::args_os(), &DockerCli::new());
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(output.stdout.as_bytes());
    let _ = stdout.flush();
    let mut stderr = std::io::stderr().lock();
    let _ = stderr.write_all(output.stderr.as_bytes());
    let _ = stderr.flush();
    std::process::exit(output.exit_code);
}
