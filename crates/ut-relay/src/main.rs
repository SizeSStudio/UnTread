fn main() {
    println!(
        "ut-relay v{} (protocol v{}, default port {}) — Wave R1 skeleton",
        env!("CARGO_PKG_VERSION"),
        ut_relay::supported_protocol_version(),
        ut_relay::DEFAULT_RELAY_PORT
    );
}
