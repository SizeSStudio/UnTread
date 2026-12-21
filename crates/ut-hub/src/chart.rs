//! Owner-only Eight-Char (四柱八字) computation backed by `tyme4rs` for
//! `$UT_HOME/agent-home/self/people.yaml` person profiles.
//!
//! Privacy boundary (DESIGN §读5.1):
//! - Birth info and computed summaries are strictly owner-only (`KbScope::Owner`).
//! - Nothing computed here ever enters `ut-kb.sqlite` work tables or logs.

use tyme4rs::tyme::Culture;
use tyme4rs::tyme::sixtycycle::SixtyCycle;
use tyme4rs::tyme::solar::SolarTime;

/// Validated solar birth input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BirthProfile {
    pub birth_date: String,
    pub birth_time: String,
    pub gender: String,
    pub timezone: Option<String>,
    pub place: Option<String>,
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChartPillar {
    pub label: String,
    pub gan_zhi: String,
    pub stem_element: String,
    pub branch_element: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementCount {
    pub element: String,
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaziChart {
    pub pillars: Vec<ChartPillar>,
    pub day_master: String,
    pub day_master_element: String,
    pub zodiac: String,
    pub elements: Vec<ElementCount>,
}

/// Validates and normalizes solar birth input into a [`BirthProfile`].
pub fn validate_birth_input(
    birth_date: &str,
    birth_time: &str,
    gender: &str,
    timezone: Option<&str>,
    place: Option<&str>,
) -> Result<BirthProfile, String> {
    let date_trim = birth_date.trim();
    let parts: Vec<&str> = date_trim.split('-').collect();
    if parts.len() != 3 {
        return Err("出生日期请使用 YYYY-MM-DD 格式".into());
    }
    let year: i32 = parts[0]
        .parse()
        .map_err(|_| "出生年份格式无效".to_owned())?;
    let month: u32 = parts[1]
        .parse()
        .map_err(|_| "出生月份格式无效".to_owned())?;
    let day: u32 = parts[2]
        .parse()
        .map_err(|_| "出生日期格式无效".to_owned())?;
    if !(1900..=2100).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err("出生日期超出支持范围（1900–2100）".into());
    }
    let time_trim = birth_time.trim();
    let tparts: Vec<&str> = time_trim.split(':').collect();
    if tparts.len() < 2 || tparts.len() > 3 {
        return Err("出生时间请使用 HH:MM 格式".into());
    }
    let hour: u32 = tparts[0]
        .parse()
        .map_err(|_| "出生小时格式无效".to_owned())?;
    let minute: u32 = tparts[1]
        .parse()
        .map_err(|_| "出生分钟格式无效".to_owned())?;
    if hour > 23 || minute > 59 {
        return Err("出生时间需在 00:00–23:59 之间".into());
    }
    let g_norm = match gender.trim().to_ascii_lowercase().as_str() {
        "male" | "man" | "m" | "男" | "乾造" => "male".to_owned(),
        "female" | "woman" | "f" | "女" | "坤造" => "female".to_owned(),
        _ => return Err("性别请填 male（男）或 female（女）".into()),
    };
    SolarTime::new(
        year as isize,
        month as usize,
        day as usize,
        hour as usize,
        minute as usize,
        0,
    )
    .map_err(|_| "公历日期无效（请检查月份与天数）".to_owned())?;

    let tz = timezone
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>());
    let pl = place
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(80).collect::<String>());

    Ok(BirthProfile {
        birth_date: format!("{year:04}-{month:02}-{day:02}"),
        birth_time: format!("{hour:02}:{minute:02}"),
        gender: g_norm,
        timezone: tz,
        place: pl,
        year,
        month,
        day,
        hour,
        minute,
    })
}

fn pillar(label: &str, sc: &SixtyCycle) -> ChartPillar {
    let stem = sc.get_heaven_stem();
    let branch = sc.get_earth_branch();
    ChartPillar {
        label: label.to_owned(),
        gan_zhi: sc.get_name(),
        stem_element: stem.get_element().get_name(),
        branch_element: branch.get_element().get_name(),
    }
}

/// Computes Eight-Char pillars and five-element counts via `tyme4rs`.
pub fn compute_bazi(profile: &BirthProfile) -> BaziChart {
    let solar = SolarTime::from_ymd_hms(
        profile.year as isize,
        profile.month as usize,
        profile.day as usize,
        profile.hour as usize,
        profile.minute as usize,
        0,
    );
    let ec = solar.get_sixty_cycle_hour().get_eight_char();
    let year_p = ec.get_year();
    let month_p = ec.get_month();
    let day_p = ec.get_day();
    let hour_p = ec.get_hour();
    let day_stem = day_p.get_heaven_stem();

    let pillars = vec![
        pillar("年柱", &year_p),
        pillar("月柱", &month_p),
        pillar("日柱", &day_p),
        pillar("时柱", &hour_p),
    ];

    let mut counts = [0u32; 5];
    let elem_order = ["木", "火", "土", "金", "水"];
    for p in &pillars {
        for el in [&p.stem_element, &p.branch_element] {
            if let Some(idx) = elem_order.iter().position(|e| *e == el) {
                counts[idx] += 1;
            }
        }
    }
    let elements = elem_order
        .iter()
        .enumerate()
        .map(|(i, name)| ElementCount {
            element: (*name).to_owned(),
            count: counts[i],
        })
        .collect();

    BaziChart {
        pillars,
        day_master: day_stem.get_name(),
        day_master_element: day_stem.get_element().get_name(),
        zodiac: year_p.get_earth_branch().get_zodiac().get_name(),
        elements,
    }
}
