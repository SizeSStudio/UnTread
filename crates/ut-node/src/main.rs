use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [
            "mcp-bridge",
            mode @ ("serve" | "connect"),
            "--socket",
            socket,
        ] => {
            let socket = PathBuf::from(socket);
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("ut-node: runtime: {e}");
                    std::process::exit(1);
                }
            };
            let r = rt.block_on(async {
                if *mode == "serve" {
                    ut_node::bridge::serve(&socket).await
                } else {
                    ut_node::bridge::connect(&socket).await
                }
            });
            if let Err(e) = r {
                eprintln!("ut-node mcp-bridge {mode}: {e}");
                std::process::exit(1);
            }
        }
        _ => println!(
            "ut-node v{} (protocol v{}) — S0 skeleton",
            env!("CARGO_PKG_VERSION"),
            ut_protocol::PROTOCOL_VERSION
        ),
    }
}
