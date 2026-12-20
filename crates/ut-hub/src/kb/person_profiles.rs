//! Owner-private person profiles (birthday, computed Eight-Char/Bazi summary, personality,
//! communication style, and taboos) stored strictly under `$UT_HOME/agent-home/self/people.yaml`.
//!
//! Privacy boundary (DESIGN §读5.1):
//! - Birth info, Bazi charts, and interpersonal notes NEVER enter `ut-kb.sqlite` work tables.
//! - Callers MUST only attach these profiles when `scope == KbScope::Owner` (authenticated owner
//!   desktop client or owner Feishu DM). Group chats, workbenches, timers, approvals, and external
//!   sessions NEVER load or see this file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::chart::{compute_bazi, validate_birth_input};

const MAX_PEOPLE_YAML_BYTES: u64 = 512 * 1024;

#[derive(Debug, Default, Deserialize)]
struct PeopleFile {
    #[serde(default)]
    people: BTreeMap<String, RawPersonProfile>,
}

#[derive(Debug, Default, Clone, Deserialize)]
struct RawPersonProfile {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    birth_date: Option<String>,
    #[serde(default)]
    birth_time: Option<String>,
    #[serde(default)]
    gender: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    place: Option<String>,
    #[serde(default)]
    bazi: Option<String>,
    #[serde(default)]
    bazi_note: Option<String>,
    #[serde(default)]
    personality: Option<String>,
    #[serde(default)]
    comm_style: Option<String>,
    #[serde(default)]
    taboos: Option<String>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ComputedBaziSummary {
    pub pillars: Vec<String>,
    pub hour_known: bool,
    pub day_master: String,
    pub day_master_element: String,
    pub zodiac: String,
    pub elements: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrivatePersonProfile {
    pub sensitivity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub birth_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub birth_time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bazi: Option<ComputedBaziSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bazi_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comm_style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taboos: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Canonical owner-private path for colleague/contact birth & communication profiles.
pub fn people_profiles_path(home: &Path) -> PathBuf {
    home.join("agent-home").join("self").join("people.yaml")
}

/// Loads all owner-private person profiles from `$UT_HOME/agent-home/self/people.yaml`.
/// Returns an empty list if the file is missing or unreadable (fail-quiet, never logs birth data).
pub fn load_owner_profiles(home: &Path) -> Vec<(String, RawProfileIndex)> {
    let path = people_profiles_path(home);
    let Ok(Some(file)) =
        crate::boot::private_file::read_regular_bounded(&path, MAX_PEOPLE_YAML_BYTES)
    else {
        return Vec::new();
    };
    let Ok(text) = String::from_utf8(file.bytes) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_yaml_ng::from_str::<PeopleFile>(&text) else {
        return Vec::new();
    };
    parsed
        .people
        .into_iter()
        .filter_map(|(key, raw)| {
            let profile = build_private_profile(&raw)?;
            let mut match_keys = vec![normalize_key(&key)];
            if let Some(n) = raw.name.as_deref() {
                match_keys.push(normalize_key(n));
            }
            for a in &raw.aliases {
                match_keys.push(normalize_key(a));
            }
            match_keys.retain(|k| !k.is_empty());
            Some((
                key,
                RawProfileIndex {
                    match_keys,
                    profile,
                },
            ))
        })
        .collect()
}

pub struct RawProfileIndex {
    match_keys: Vec<String>,
    profile: PrivatePersonProfile,
}

/// Looks up an owner-private profile matching `entity_id`, `name`, or any of `aliases`.
pub fn match_profile(
    profiles: &[(String, RawProfileIndex)],
    entity_id: &str,
    name: &str,
    aliases: &[String],
) -> Option<PrivatePersonProfile> {
    if profiles.is_empty() {
        return None;
    }
    let mut needles = vec![normalize_key(entity_id), normalize_key(name)];
    for a in aliases {
        needles.push(normalize_key(a));
    }
    needles.retain(|k| !k.is_empty());
    for (_, entry) in profiles {
        if entry
            .match_keys
            .iter()
            .any(|mk| needles.iter().any(|n| n == mk))
        {
            return Some(entry.profile.clone());
        }
    }
    None
}

fn build_private_profile(raw: &RawPersonProfile) -> Option<PrivatePersonProfile> {
    let birth_date = clean_opt(raw.birth_date.as_deref());
    let birth_time = clean_opt(raw.birth_time.as_deref());
    let place = clean_opt(raw.place.as_deref());
    let bazi_note = clean_opt(raw.bazi_note.as_deref()).or_else(|| clean_opt(raw.bazi.as_deref()));
    let personality = clean_opt(raw.personality.as_deref());
    let comm_style = clean_opt(raw.comm_style.as_deref());
    let taboos = clean_opt(raw.taboos.as_deref());
    let notes = clean_opt(raw.notes.as_deref());

    let computed_bazi = birth_date.as_deref().and_then(|d| {
        let hour_known = birth_time.is_some();
        let time_str = birth_time.as_deref().unwrap_or("12:00");
        let gender = raw.gender.as_deref().unwrap_or("male");
        let bp = validate_birth_input(
            d,
            time_str,
            gender,
            raw.timezone.as_deref(),
            place.as_deref(),
        )
        .ok()?;
        let chart = compute_bazi(&bp);
        let pillars: Vec<String> = chart
            .pillars
            .iter()
            .take(if hour_known { 4 } else { 3 })
            .map(|p| format!("{}:{}", p.label, p.gan_zhi))
            .collect();
        let elements: Vec<String> = chart
            .elements
            .iter()
            .map(|e| format!("{}{}", e.element, e.count))
            .collect();
        Some(ComputedBaziSummary {
            pillars,
            hour_known,
            day_master: chart.day_master,
            day_master_element: chart.day_master_element,
            zodiac: chart.zodiac,
            elements,
        })
    });

    if birth_date.is_none()
        && bazi_note.is_none()
        && personality.is_none()
        && comm_style.is_none()
        && taboos.is_none()
        && notes.is_none()
    {
        return None;
    }

    Some(PrivatePersonProfile {
        sensitivity: "private_self".into(),
        birth_date,
        birth_time,
        place,
        bazi: computed_bazi,
        bazi_note,
        personality,
        comm_style,
        taboos,
        notes,
    })
}

fn clean_opt(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn normalize_key(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ':' || (0x4E00..=0x9FFF).contains(&(*c as u32)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn loads_fictitious_birth_profile_computes_bazi_and_matches_by_entity_or_alias() {
        let dir = TempDir::new().unwrap();
        let path = people_profiles_path(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"
version: 1
people:
  ent:person:alex-lin:
    name: "Alex Lin"
    aliases: ["林亚历"]
    birth_date: "1990-05-12"
    birth_time: "09:30"
    gender: "male"
    personality: "重逻辑、偏谨慎"
    comm_style: "先给结论和事实依据"
    taboos: "避免临时无预告改期"
  ent:person:sam-wu:
    name: "Sam Wu"
    birth_date: "1988-11-03"
    personality: "直爽高效"
"#,
        )
        .unwrap();

        let profiles = load_owner_profiles(dir.path());
        assert_eq!(profiles.len(), 2);

        let alex = match_profile(&profiles, "ent:person:alex-lin", "Alex Lin", &[])
            .expect("matched by entity_id");
        assert_eq!(alex.sensitivity, "private_self");
        let bazi = alex.bazi.expect("full 4-pillar bazi computed");
        assert!(bazi.hour_known);
        assert_eq!(bazi.pillars.len(), 4);
        assert!(!bazi.day_master.is_empty());
        assert_eq!(alex.comm_style.as_deref(), Some("先给结论和事实依据"));

        // Match by Chinese alias even if entity_id differs.
        let alex_by_alias =
            match_profile(&profiles, "ent:person:other", "林亚历", &[]).expect("matched by alias");
        assert_eq!(alex_by_alias.birth_date.as_deref(), Some("1990-05-12"));

        // Date-only profile computes 3 pillars without inventing hour pillar.
        let sam = match_profile(&profiles, "ent:person:sam-wu", "Sam Wu", &[]).unwrap();
        let sam_bazi = sam.bazi.unwrap();
        assert!(!sam_bazi.hour_known);
        assert_eq!(sam_bazi.pillars.len(), 3);
    }
}
