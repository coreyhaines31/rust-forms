//! The `rust-forms` program: reads `FORMS_*` settings and serves the endpoint until Ctrl-C or
//! SIGTERM. Exits 0 after a clean stop, 1 when it cannot serve, and 2 for a bad setting.

use std::net::TcpListener;
use std::process::ExitCode;
use std::sync::Arc;

use rust_forms::{http, notify, settings_from, App};

fn main() -> ExitCode {
    let (settings, listen) = match settings_from(|name| std::env::var(name).ok()) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("rust-forms: {e}");
            return ExitCode::from(2);
        }
    };
    let host = listen.host();
    let cannot_serve = || {
        eprintln!("rust-forms: could not serve on {host}:{}", listen.port);
        ExitCode::from(1)
    };
    let Ok(listener) = TcpListener::bind((host, listen.port)) else {
        return cannot_serve();
    };
    let Ok(stopper) = http::stopper(&listener) else {
        return cannot_serve();
    };
    let on_signal = stopper.clone();
    if let Err(e) = ctrlc::set_handler(move || on_signal.stop()) {
        eprintln!("rust-forms: could not watch for Ctrl-C and SIGTERM: {e}");
        return ExitCode::from(1);
    }
    eprintln!(
        "rust-forms: listening on http://{host}:{} (data: {}, listing: {}, email: {})",
        listen.port,
        settings.data_path,
        if settings.token.is_empty() {
            "off"
        } else {
            "on"
        },
        if notify::notice_on(&settings) {
            "on"
        } else {
            "off"
        },
    );
    let max_body = settings.max_body;
    match http::serve(listener, Arc::new(App::new(settings)), max_body, stopper) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => cannot_serve(),
    }
}
