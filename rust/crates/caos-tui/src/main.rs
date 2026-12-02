//! Optional full-screen CAOS session client.
mod tui;

fn main() -> std::process::ExitCode {
    caos_cli::host_runtime::ensure_helper_on_path();
    caos_cli::host_runtime::install_ticket_transport();
    caos::set_secret_readers(caos_cli::secret_store::reader_keys());
    let args: Vec<String> = std::env::args().skip(1).collect();
    match tui::run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("caos-tui: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
