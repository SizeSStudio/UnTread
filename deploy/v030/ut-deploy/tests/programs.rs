//! The production `Systemd` and `Https` against stand-in `systemctl` / `journalctl` / `curl` scripts: the argument
//! shapes they send and the output they parse, which the fake-service tests in deploy_rollback.rs never touch.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use ut_deploy::deploy::UP_MARKER;
use ut_deploy::service::{Health, MANAGED_BY, Service, Systemd};
use ut_deploy::source::{Https, Source};

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// State in files: `inv` (InvocationID), `active`, `sub`, `journal-<inv>`; every call appended to `calls`.
fn fake_systemd(t: &Path, unit_file: &Path) -> Systemd {
    let sc = script(
        t,
        "systemctl",
        &format!(
            r#"S={s}
echo "$*" >> "$S/calls"
case "$1" in
  start) n=$(( $(cat "$S/n" 2>/dev/null || echo 0) + 1 )); echo $n > "$S/n"; echo "inv$n" > "$S/inv"
         echo active > "$S/active"; echo running > "$S/sub"
         printf 'starting\nnot yet: hub up (quoted)\n' > "$S/journal-inv$n" ;;
  stop|try-restart) ;;
  show)
    if [ "$4" = --value ]; then
      case "$3" in InvocationID) cat "$S/inv" ;; ActiveState) cat "$S/active" ;; SubState) cat "$S/sub" ;; esac
    else
      echo "LoadState=loaded"; echo "FragmentPath={unit}"
      echo "ExecStart={{ path=/srv/data/ut-app/current/ut-hub ; argv[]=/srv/data/ut-app/current/ut-hub ; }}"
    fi ;;
esac
"#,
            s = t.display(),
            unit = unit_file.display()
        ),
    );
    let jc = script(
        t,
        "journalctl",
        &format!(
            "S={}\necho \"$*\" >> \"$S/jcalls\"\nid=${{1#_SYSTEMD_INVOCATION_ID=}}\ncat \"$S/journal-$id\"\n",
            t.display()
        ),
    );
    Systemd::with_programs(sc, jc)
}

#[test]
fn systemd_matches_the_run_and_the_line_start() {
    let tmp = TempDir::new().unwrap();
    let t = tmp.path();
    let unit = t.join("ut-hub.service");
    fs::write(&unit, format!("{MANAGED_BY} (v0.30)\n[Service]\n")).unwrap();
    let mut sd = fake_systemd(t, &unit);

    let run = sd.start("ut-hub.service").unwrap();
    assert_eq!(run, "inv1");
    // Only a quote of the marker so far.
    assert_eq!(
        sd.health("ut-hub.service", &run, UP_MARKER).unwrap(),
        Health::Starting
    );
    fs::write(
        t.join("journal-inv1"),
        "starting\nhub up (ut-hub v0.30.0, …)\n",
    )
    .unwrap();
    assert_eq!(
        sd.health("ut-hub.service", &run, UP_MARKER).unwrap(),
        Health::Up
    );
    let jcalls = fs::read_to_string(t.join("jcalls")).unwrap();
    assert!(
        jcalls.contains("_SYSTEMD_INVOCATION_ID=inv1 -o cat --no-pager -q"),
        "{jcalls}"
    );

    // Restart=always brought it back under another invocation: that run is dead, whatever the new one prints.
    fs::write(t.join("inv"), "inv2\n").unwrap();
    assert_eq!(
        sd.health("ut-hub.service", &run, UP_MARKER).unwrap(),
        Health::Dead
    );
    fs::write(t.join("inv"), "inv1\n").unwrap();
    fs::write(t.join("sub"), "auto-restart\n").unwrap();
    assert_eq!(
        sd.health("ut-hub.service", &run, UP_MARKER).unwrap(),
        Health::Dead
    );

    assert_eq!(sd.active_state("ut-hub.service").unwrap(), "active");
    let info = sd.unit_info("ut-hub.service").unwrap();
    assert!(info.loaded && info.managed, "{info:?}");
    assert!(
        info.exec_start
            .contains("path=/srv/data/ut-app/current/ut-hub")
    );
    fs::write(&unit, "# UnTread hub (TS)\n[Service]\n").unwrap();
    assert!(!sd.unit_info("ut-hub.service").unwrap().managed);

    sd.try_restart("ut-relay.service").unwrap();
    sd.stop("ut-hub.service").unwrap();
    let calls = fs::read_to_string(t.join("calls")).unwrap();
    assert!(calls.contains("start ut-hub.service\nshow -p InvocationID --value ut-hub.service\n"));
    assert!(calls.contains("show -p LoadState -p FragmentPath -p ExecStart ut-hub.service"));
    assert!(calls.contains("try-restart ut-relay.service\nstop ut-hub.service\n"));
}

#[test]
fn systemd_reports_a_failed_systemctl() {
    let tmp = TempDir::new().unwrap();
    let sc = script(
        tmp.path(),
        "systemctl",
        "echo 'Unit ut-hub.service not found.' >&2\nexit 5\n",
    );
    let mut sd = Systemd::with_programs(sc, "/nonexistent/journalctl");
    let err = sd.start("ut-hub.service").unwrap_err().to_string();
    assert!(
        err.contains("systemctl start ut-hub.service") && err.contains("not found"),
        "{err}"
    );
}

#[test]
fn https_lists_server_releases_and_downloads_by_tag() {
    let tmp = TempDir::new().unwrap();
    let t = tmp.path();
    // Page 1: a client release, a draft, a prerelease, two server releases; fewer than 100, so no page 2.
    fs::write(
        t.join("page1.json"),
        r#"[
          {"tag_name":"client-v9.0.0","draft":false,"prerelease":false},
          {"tag_name":"ut-v0.31.0","draft":true,"prerelease":false},
          {"tag_name":"ut-v0.30.5-rc1","draft":false,"prerelease":true},
          {"tag_name":"ut-v0.30.4","draft":false,"prerelease":false},
          {"tag_name":"ut-v0.30.10","draft":false,"prerelease":false},
          {"tag_name":"ut-v0.30.11"}
        ]"#,
    )
    .unwrap();
    fs::write(t.join("asset"), "bytes").unwrap();
    let curl = script(
        t,
        "curl",
        &format!(
            r#"S={s}
echo "$*" >> "$S/calls"
out=""; url=""
while [ $# -gt 0 ]; do case "$1" in -o) out=$2; shift 2 ;; -H|--proto|--proto-redir|--retry|--connect-timeout|--max-time|--max-filesize) shift 2 ;; *) url=$1; shift ;; esac; done
case "$url" in
  *api.example.invalid*page=1) cat "$S/page1.json" ;;
  *api.example.invalid*) echo '[]' ;;
  */download/ut-v0.30.10/VERSION) cp "$S/asset" "$out" ;;
  *) exit 22 ;;
esac
"#,
            s = t.display()
        ),
    );
    let src = Https::with_urls(
        "https://dl.example.invalid/o/r/releases",
        "https://api.example.invalid/repos/o/r/releases",
    )
    .unwrap()
    .with_curl(&curl);

    let mut tags = src.tags().unwrap().unwrap();
    tags.sort();
    assert_eq!(
        tags,
        ["ut-v0.30.10", "ut-v0.30.4"],
        "no drafts, prereleases, client tags or unknown flags"
    );
    assert_eq!(
        ut_deploy::release::newest(tags.iter().map(String::as_str)).as_deref(),
        Some("ut-v0.30.10")
    );

    let dest = t.join("got");
    src.fetch(Some("ut-v0.30.10"), "VERSION", &dest).unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "bytes");
    assert!(src.fetch(Some("ut-v0.30.10"), "missing", &dest).is_err());
    assert!(
        src.fetch(None, "VERSION", &dest).is_err(),
        "no tag, no download"
    );

    let calls = fs::read_to_string(t.join("calls")).unwrap();
    for line in calls.lines() {
        assert!(
            line.contains("--proto =https --proto-redir =https --tlsv1.2"),
            "{line}"
        );
    }
    assert!(calls.contains("Accept: application/vnd.github+json"));
    assert!(calls.contains("https://api.example.invalid/repos/o/r/releases?per_page=100&page=1"));
    assert!(!calls.contains("page=2"), "a short page is the last one");
    assert!(calls.contains("https://dl.example.invalid/o/r/releases/download/ut-v0.30.10/VERSION"));
}
