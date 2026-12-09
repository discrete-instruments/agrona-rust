use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    match agrona_cli::run_os_args(std::env::args_os().skip(1)) {
        Ok(out) => {
            let mut stdout = io::stdout().lock();
            if let Err(err) = stdout
                .write_all(out.as_bytes())
                .and_then(|()| stdout.flush())
            {
                if err.kind() == io::ErrorKind::BrokenPipe {
                    return ExitCode::SUCCESS;
                }
                eprintln!("error: failed to write stdout: {err}");
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(1)
        }
    }
}
