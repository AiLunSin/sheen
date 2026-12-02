//! Standalone local service for the Sheen web UI.
//!
//! The server lives in `sheen-service`'s library so the native `sheen-studio`
//! window can host the same routes. This binary prints the tokenized URL and
//! blocks until the process is stopped.

fn main() {
    match sheen_service::start_from_env() {
        Ok(service) => {
            println!("sheen-service listening on {}", service.url());
            loop {
                std::thread::park();
            }
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
