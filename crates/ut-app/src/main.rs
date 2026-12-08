fn main() {
    println!(
        "ut-app v{} (default mode: {:?}) — ready for Wave R0 P-R1 longbridge/nsh wiring",
        env!("CARGO_PKG_VERSION"),
        ut_app::default_launch_mode()
    );
}
