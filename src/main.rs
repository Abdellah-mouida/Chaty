#[tokio::main]
async fn main() {
    if let Err(err) = chaty::cli::run_cli().await {
        eprintln!("chaty: {err}");
        std::process::exit(1);
    }
}
