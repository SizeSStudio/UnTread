//! Local runtime file loaders (`secrets.env`, `private_file` fd-checked reads, and minimal
//! `lark_cli.home` discovery for `ut sources sync`).

pub mod private_file;
pub mod secrets;

use std::path::PathBuf;

use serde::Deserialize;

use crate::home::UtHome;

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Default, Deserialize)]
struct HubLarkCliFile {
    #[serde(default)]
    lark_cli: LarkCliSection,
}

#[derive(Debug, Default, Deserialize)]
struct LarkCliSection {
    #[serde(default)]
    home: Option<PathBuf>,
}

/// Resolves the `lark-cli` home directory from `$UT_HOME/config/hub.yaml` (`lark_cli.home`),
/// falling back to `$UT_HOME/lark` when unset or unreadable.
pub fn lark_cli_home(home: &UtHome) -> PathBuf {
    let hub_yaml = home.config_dir().join("hub.yaml");
    let configured = private_file::read_checked(
        &hub_yaml,
        MAX_CONFIG_BYTES,
        private_file::Strictness::NoForeignWrite,
    )
    .ok()
    .flatten()
    .and_then(|bytes| std::str::from_utf8(&bytes).ok().map(str::to_owned))
    .and_then(|text| serde_yaml_ng::from_str::<Option<HubLarkCliFile>>(&text).ok().flatten())
    .and_then(|f| f.lark_cli.home);
    configured.unwrap_or_else(|| home.root().join("lark"))
}
