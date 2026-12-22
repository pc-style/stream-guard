//! Puts the icon and the name into the program for Windows.

use std::env;

fn main() {
    println!("cargo::rerun-if-changed=icons/pii-guard.ico");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let result = winresource::WindowsResource::new()
        .set_icon("icons/pii-guard.ico")
        .set("ProductName", "PII Guard")
        .set("FileDescription", "PII Guard")
        .compile();
    if let Err(e) = result {
        println!("cargo::error=the icon can't be added: {e}");
    }
}
