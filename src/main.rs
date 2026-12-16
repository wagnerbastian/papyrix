//! Ablage desktop app: connects to the Ablage server on your Linux machine.
//!
//!   ablage                      window (connect to server, or work with a local folder)
//!   ablage --screenshot f.png   draw ~120 frames, save a picture, exit
//!   ablage --server / --mcp / --add-user   same as the ablage-server program

mod ui;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("Papyrix – Desktop-App\n\nablage                       Fenster öffnen (mit Server verbinden)\nablage --screenshot bild.png Bildschirmfoto speichern und beenden\n\n{}", ablage::cli::SERVER_HELP);
        return;
    }
    if ablage::cli::run(&args, false) {
        return;
    }
    let screenshot = ablage::cli::arg_value(&args, "--screenshot");
    ui::run(screenshot);
}
