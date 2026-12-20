use handkite_host::{device_health, host_config};
use std::path::Path;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 || args[1] != "--config" {
        eprintln!("usage: handkite-doctor --config FILE");
        std::process::exit(2);
    }
    let config = match host_config::load_config(Path::new(&args[2])) {
        Ok(binding) => binding,
        Err(error) => {
            eprintln!("handkite-doctor: {error}");
            std::process::exit(2);
        }
    };
    if config.backend() == host_config::Backend::Native {
        match device_health::native_status(&config) {
            Ok(output) => println!("{output}"),
            Err(reason) => {
                eprintln!("handkite-doctor: {reason}");
                std::process::exit(1);
            }
        }
        return;
    }
    let health = device_health::inspect(config.binding().usb_id.clone());
    match serde_json::to_string(&health) {
        Ok(output) => println!("{output}"),
        Err(_) => {
            eprintln!("handkite-doctor: cannot encode health result");
            std::process::exit(2);
        }
    }
    if !health.observation_ready() {
        std::process::exit(1);
    }
}
