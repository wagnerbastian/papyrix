//! The server program for the Linux machine. No window, no desktop libraries needed.
//! Holds the documents, does OCR / AI / filing / mail, and serves browser, desktop app and MCP.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    ablage::cli::run(&args, true);
}
