use std::io;
use std::process::ExitCode;

/// Package-named MCP stdio entrypoint matching Python's `find-my-session` console script.
fn main() -> ExitCode {
    match fms_mcp::serve_stdio() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("find-my-session: {err}");
            ExitCode::from(2)
        }
    }
}
