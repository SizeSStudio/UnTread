fn main() {
    println!(
        "ut-app v{} (protocol v{}) — S0 skeleton, nsh wiring lands with probe P1",
        env!("CARGO_PKG_VERSION"),
        ut_protocol::PROTOCOL_VERSION
    );
}
