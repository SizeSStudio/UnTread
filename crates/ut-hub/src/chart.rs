//! Owner-only Chinese calendar, Eight-Char (四柱八字), Twelve-Palace (十二宫), and SVG chart engine
//! backed by `tyme4rs` (12 §7.1, §9.1).
//!
//! Privacy boundary (DESIGN §读5.1):
//! - Birth info and generated charts are strictly owner-only (authenticated `/api/v1` client).
//! - Nothing from `self.yaml` or computed charts is ever logged, indexed in `ut-kb`, or exposed to
//!   work/group/timer/job sessions.

use serde::{Deserialize, Serialize};
use tyme4rs::tyme::Culture;
use tyme4rs::tyme::eightchar::{ChildLimit, DecadeFortune};
use tyme4rs::tyme::enums::Gender;
use tyme4rs::tyme::sixtycycle::{EarthBranch, HeavenStem, SixtyCycle};
use tyme4rs::tyme::solar::SolarTime;
use ut_protocol::api::views::{
    BaziChartView, ChartPillarView, DecadeLuckView, ElementCountView, OwnerChartView,
    PalaceSummaryView, SelfPageSummaryView,
};

const PALACE_NAMES: [&str; 12] = [
    "命宫", "兄弟", "夫妻", "子女", "财帛", "疾厄", "迁移", "交友", "官禄", "田宅", "福德", "父母",
];

const BRANCH_NAMES: [&str; 12] = [
    "子", "丑", "寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥",
];

const STEM_NAMES: [&str; 10] = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"];

/// Parsed owner birth profile from `agent-home/self.yaml` (or `self/profile.yaml`).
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

#[derive(Debug, Default, Deserialize)]
struct RawSelfYaml {
    #[serde(default)]
    birth_date: Option<String>,
    #[serde(default)]
    birth_time: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    time: Option<String>,
    #[serde(default)]
    calendar: Option<String>,
    #[serde(default)]
    gender: Option<String>,
    #[serde(default)]
    sex: Option<String>,
    #[serde(default)]
    timezone: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    tz: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    place: Option<String>,
    #[serde(default)]
    birth: Option<RawBirthNested>,
}

#[derive(Debug, Default, Deserialize)]
struct RawBirthNested {
    #[serde(default)]
    calendar: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    time: Option<String>,
    #[serde(default)]
    gender: Option<String>,
    #[serde(default)]
    sex: Option<String>,
    #[serde(default)]
    timezone: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    tz: Option<serde_yaml_ng::Value>,
    #[serde(default)]
    place: Option<String>,
    #[serde(default)]
    city: Option<String>,
}

fn yaml_tz_to_string(v: Option<&serde_yaml_ng::Value>) -> Option<String> {
    match v? {
        serde_yaml_ng::Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        serde_yaml_ng::Value::Number(n) => Some(if let Some(i) = n.as_i64() {
            if i >= 0 {
                format!("UTC+{i}")
            } else {
                format!("UTC{i}")
            }
        } else {
            n.to_string()
        }),
        _ => None,
    }
}

#[derive(Debug, Serialize)]
struct CanonicalSelfYaml<'a> {
    birth: CanonicalBirth<'a>,
}

#[derive(Debug, Serialize)]
struct CanonicalBirth<'a> {
    calendar: &'static str,
    date: &'a str,
    time: &'a str,
    gender: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    timezone: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<&'a str>,
}

/// Validates and normalizes owner birth input into a [`BirthProfile`].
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
    // Verify calendar validity via SolarTime::new (rejects e.g. 2025-02-30).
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

/// Parses `self.yaml` (supports nested `birth:`, numeric UTC offset `timezone: 8`, and legacy flat keys).
pub fn parse_self_yaml(yaml: &str) -> Result<Option<BirthProfile>, String> {
    let raw: RawSelfYaml =
        serde_yaml_ng::from_str(yaml).map_err(|e| format!("self.yaml 解析失败：{e}"))?;
    let nested = raw.birth.as_ref();
    let calendar = nested
        .and_then(|b| b.calendar.as_deref())
        .or(raw.calendar.as_deref())
        .map(|s| s.trim().to_ascii_lowercase());
    if let Some(cal) = calendar.as_deref()
        && cal != "solar"
        && cal != "gregorian"
        && !cal.is_empty()
    {
        return Err("当前档案为非公历出生日期，请在命盘设置中保存公历日期后再排盘".into());
    }
    let date = nested
        .and_then(|b| b.date.as_deref())
        .or(raw.birth_date.as_deref())
        .or(raw.date.as_deref());
    let Some(date) = date.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let time = nested
        .and_then(|b| b.time.as_deref())
        .or(raw.birth_time.as_deref())
        .or(raw.time.as_deref())
        .unwrap_or("12:00");
    let gender = nested
        .and_then(|b| b.gender.as_deref().or(b.sex.as_deref()))
        .or(raw.gender.as_deref())
        .or(raw.sex.as_deref())
        .unwrap_or("male");
    let tz = yaml_tz_to_string(
        nested
            .and_then(|b| b.timezone.as_ref().or(b.tz.as_ref()))
            .or(raw.timezone.as_ref())
            .or(raw.tz.as_ref()),
    );
    let place = nested
        .and_then(|b| b.place.as_deref().or(b.city.as_deref()))
        .or(raw.place.as_deref());
    validate_birth_input(date, time, gender, tz.as_deref(), place).map(Some)
}

/// Renders a clean canonical `self.yaml` document for `agent-home/self.yaml`, preserving both
/// top-level keys (`measure`, `lenses`, `month`, etc.) and nested `birth` subkeys (`longitude`,
/// `shichen`, etc.).
pub fn merge_self_yaml(existing: Option<&str>, profile: &BirthProfile) -> String {
    if let Some(raw) = existing
        && let Ok(mut root) = serde_yaml_ng::from_str::<serde_yaml_ng::Mapping>(raw)
    {
        let birth_key = serde_yaml_ng::Value::String("birth".into());
        let mut birth_map = match root.remove(&birth_key) {
            Some(serde_yaml_ng::Value::Mapping(m)) => m,
            _ => serde_yaml_ng::Mapping::new(),
        };
        birth_map.insert(
            serde_yaml_ng::Value::String("calendar".into()),
            serde_yaml_ng::Value::String("solar".into()),
        );
        birth_map.insert(
            serde_yaml_ng::Value::String("date".into()),
            serde_yaml_ng::Value::String(profile.birth_date.clone()),
        );
        birth_map.insert(
            serde_yaml_ng::Value::String("time".into()),
            serde_yaml_ng::Value::String(profile.birth_time.clone()),
        );
        birth_map.insert(
            serde_yaml_ng::Value::String("gender".into()),
            serde_yaml_ng::Value::String(profile.gender.clone()),
        );
        if let Some(tz) = &profile.timezone {
            birth_map.insert(
                serde_yaml_ng::Value::String("timezone".into()),
                serde_yaml_ng::Value::String(tz.clone()),
            );
        }
        if let Some(pl) = &profile.place {
            birth_map.insert(
                serde_yaml_ng::Value::String("place".into()),
                serde_yaml_ng::Value::String(pl.clone()),
            );
        }
        root.insert(birth_key, serde_yaml_ng::Value::Mapping(birth_map));
        if let Ok(merged) = serde_yaml_ng::to_string(&root) {
            return format!("# 仅本人可见，不进知识库、工作台或他人会话\n{merged}");
        }
    }
    format_self_yaml(profile)
}

/// Renders a clean canonical `self.yaml` document for `agent-home/self.yaml`.
pub fn format_self_yaml(profile: &BirthProfile) -> String {
    let doc = CanonicalSelfYaml {
        birth: CanonicalBirth {
            calendar: "solar",
            date: &profile.birth_date,
            time: &profile.birth_time,
            gender: &profile.gender,
            timezone: profile.timezone.as_deref(),
            place: profile.place.as_deref(),
        },
    };
    let body = serde_yaml_ng::to_string(&doc).unwrap_or_default();
    format!("# 仅本人可见，不进知识库、工作台或他人会话\n{body}")
}

/// Builds a complete [`OwnerChartView`] from an optional [`BirthProfile`] and `self/` page summaries.
pub fn build_owner_chart(
    profile: Option<&BirthProfile>,
    self_pages: Vec<SelfPageSummaryView>,
    notice: Option<String>,
) -> OwnerChartView {
    let Some(p) = profile else {
        return OwnerChartView {
            configured: false,
            profile_summary: None,
            birth_date: None,
            birth_time: None,
            gender: None,
            timezone: None,
            place: None,
            bazi: None,
            self_pages,
            notice,
        };
    };
    let gender_cn = if p.gender == "female" { "女" } else { "男" };
    let mut summary = format!("公历 {} {} · {}", p.birth_date, p.birth_time, gender_cn);
    if let Some(pl) = p.place.as_deref().filter(|s| !s.is_empty()) {
        summary.push_str(&format!(" · {pl}"));
    }
    let bazi = compute_bazi(p);
    OwnerChartView {
        configured: true,
        profile_summary: Some(summary),
        birth_date: Some(p.birth_date.clone()),
        birth_time: Some(p.birth_time.clone()),
        gender: Some(p.gender.clone()),
        timezone: p.timezone.clone(),
        place: p.place.clone(),
        bazi: Some(bazi),
        self_pages,
        notice,
    }
}

fn pillar_view(
    label: &str,
    sc: &SixtyCycle,
    day_stem: &HeavenStem,
    is_day: bool,
) -> ChartPillarView {
    let stem = sc.get_heaven_stem();
    let branch = sc.get_earth_branch();
    let ten_god = if is_day {
        "日主".to_owned()
    } else {
        day_stem.get_ten_star(stem.clone()).get_name()
    };
    let hidden_stems = branch
        .get_hide_heaven_stems()
        .into_iter()
        .map(|h| h.get_heaven_stem().get_name())
        .collect();
    ChartPillarView {
        label: label.to_owned(),
        stem: stem.get_name(),
        branch: branch.get_name(),
        gan_zhi: sc.get_name(),
        nayin: sc.get_sound().get_name(),
        ten_god,
        hidden_stems,
        stem_element: stem.get_element().get_name(),
        branch_element: branch.get_element().get_name(),
    }
}

/// Computes the Five-Tiger stem offset for 寅宫 (index 2) from the birth year's Heavenly Stem.
fn tiger_start_stem(year_stem: &str) -> usize {
    match year_stem {
        "甲" | "己" => 2, // 丙寅
        "乙" | "庚" => 4, // 戊寅
        "丙" | "辛" => 6, // 庚寅
        "丁" | "壬" => 8, // 壬寅
        _ => 0,           // 甲寅
    }
}

fn branch_index(branch_name: &str) -> usize {
    BRANCH_NAMES
        .iter()
        .position(|b| *b == branch_name)
        .unwrap_or(0)
}

/// Computes the 12 palaces ordered from 命宫 counter-clockwise across Earthly Branches.
fn build_palaces(
    year_stem: &str,
    life_branch: &EarthBranch,
    body_branch: &EarthBranch,
) -> Vec<PalaceSummaryView> {
    let life_idx = branch_index(&life_branch.get_name());
    let body_idx = branch_index(&body_branch.get_name());
    let yin_stem = tiger_start_stem(year_stem);

    // Traditional 12-palace order runs counter-clockwise from 命宫 (index decrements mod 12).
    (0..12usize)
        .map(|offset| {
            let b_idx = (life_idx + 12 - offset) % 12;
            let branch = BRANCH_NAMES[b_idx];
            // Offset from 寅 (index 2) to derive palace stem via 五虎遁.
            let from_yin = (b_idx + 12 - 2) % 12;
            let stem = STEM_NAMES[(yin_stem + from_yin) % 10];
            let is_life = b_idx == life_idx;
            let is_body = b_idx == body_idx;
            let note = match (is_life, is_body) {
                (true, true) => Some("身命同宫".to_owned()),
                (true, false) => Some("立命之宫".to_owned()),
                (false, true) => Some("身宫所在".to_owned()),
                _ => None,
            };
            PalaceSummaryView {
                name: PALACE_NAMES[offset].to_owned(),
                gan_zhi: format!("{stem}{branch}"),
                branch: branch.to_owned(),
                is_life_palace: is_life,
                is_body_palace: is_body,
                note,
            }
        })
        .collect()
}

/// Computes full Eight-Char + Twelve-Palace data and SVG visualizations via `tyme4rs`.
pub fn compute_bazi(profile: &BirthProfile) -> BaziChartView {
    let solar = SolarTime::from_ymd_hms(
        profile.year as isize,
        profile.month as usize,
        profile.day as usize,
        profile.hour as usize,
        profile.minute as usize,
        0,
    );
    let lunar = solar.get_lunar_hour();
    let sc_hour = solar.get_sixty_cycle_hour();
    let ec = sc_hour.get_eight_char();

    let year_p = ec.get_year();
    let month_p = ec.get_month();
    let day_p = ec.get_day();
    let hour_p = ec.get_hour();
    let day_stem = day_p.get_heaven_stem();

    let pillars = vec![
        pillar_view("年柱", &year_p, &day_stem, false),
        pillar_view("月柱", &month_p, &day_stem, false),
        pillar_view("日柱", &day_p, &day_stem, true),
        pillar_view("时柱", &hour_p, &day_stem, false),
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
    let total: u32 = counts.iter().sum::<u32>().max(1);
    let elements: Vec<ElementCountView> = elem_order
        .iter()
        .enumerate()
        .map(|(i, name)| ElementCountView {
            element: (*name).to_owned(),
            count: counts[i],
            percent: (counts[i] * 100 + total / 2) / total,
        })
        .collect();

    let gender_enum = if profile.gender == "female" {
        Gender::WOMAN
    } else {
        Gender::MAN
    };
    let child_limit = ChildLimit::from_solar_time(solar, gender_enum);
    let decades: Vec<DecadeLuckView> = (0..8isize)
        .map(|idx| {
            let df = DecadeFortune::from_child_limit(child_limit.clone(), idx);
            let sc = df.get_sixty_cycle();
            let ten_god = day_stem.get_ten_star(sc.get_heaven_stem()).get_name();
            DecadeLuckView {
                start_age: df.get_start_age().max(0) as u32,
                end_age: df.get_end_age().max(0) as u32,
                start_year: df.get_start_sixty_cycle_year().get_year() as i32,
                gan_zhi: sc.get_name(),
                ten_god,
            }
        })
        .collect();

    let life_sign = ec.get_own_sign();
    let body_sign = ec.get_body_sign();
    let fetal_origin = ec.get_fetal_origin();
    let palaces = build_palaces(
        &year_p.get_heaven_stem().get_name(),
        &life_sign.get_earth_branch(),
        &body_sign.get_earth_branch(),
    );

    let solar_text = format!(
        "{:04}年{:02}月{:02}日 {:02}:{:02}",
        profile.year, profile.month, profile.day, profile.hour, profile.minute
    );
    let lunar_text = lunar.to_string();
    let zodiac = year_p.get_earth_branch().get_zodiac().get_name();
    let solar_term = solar.get_term().get_name();
    let day_master = day_stem.get_name();
    let day_master_element = day_stem.get_element().get_name();
    let life_palace = life_sign.get_name();
    let body_palace = body_sign.get_name();
    let fetal_origin_name = fetal_origin.get_name();

    let svg_markup = build_bazi_svg(
        &solar_text,
        &lunar_text,
        &zodiac,
        &solar_term,
        &pillars,
        &elements,
        &decades,
    );
    let palace_svg_markup = build_palace_svg(
        &solar_text,
        &lunar_text,
        &day_master,
        &day_master_element,
        &life_palace,
        &body_palace,
        &fetal_origin_name,
        &palaces,
    );

    BaziChartView {
        solar_text,
        lunar_text,
        zodiac,
        solar_term,
        day_master,
        day_master_element,
        life_palace,
        body_palace,
        fetal_origin: fetal_origin_name,
        pillars,
        elements,
        decades,
        palaces,
        svg_markup,
        palace_svg_markup,
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn element_accent(el: &str) -> &'static str {
    match el {
        "木" => "#4E7A5B",
        "火" => "#A65344",
        "土" => "#8C714A",
        "金" => "#6C727F",
        "水" => "#466987",
        _ => "#5C5B58",
    }
}

/// Editorial four-pillar + five-element + decade-luck SVG diagram (warm parchment & restrained ink).
fn build_bazi_svg(
    solar_text: &str,
    lunar_text: &str,
    zodiac: &str,
    solar_term: &str,
    pillars: &[ChartPillarView],
    elements: &[ElementCountView],
    decades: &[DecadeLuckView],
) -> String {
    let mut s = String::with_capacity(4096);
    s.push_str(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="760" height="410" viewBox="0 0 760 410">"##,
    );
    s.push_str(r##"<rect x="0" y="0" width="760" height="410" rx="12" fill="#FAF9F7" stroke="#E5E2DC" stroke-width="1"/>"##);
    s.push_str(&format!(
        r##"<text x="28" y="34" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="14" font-weight="600" fill="#1F1E1C">四柱八字 · {}</text>"##,
        xml_escape(solar_text)
    ));
    s.push_str(&format!(
        r##"<text x="28" y="54" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#6F6D68">{} · 生肖{} · 节气 {}</text>"##,
        xml_escape(lunar_text),
        xml_escape(zodiac),
        xml_escape(solar_term)
    ));
    s.push_str(r##"<line x1="28" y1="68" x2="732" y2="68" stroke="#E5E2DC" stroke-width="1"/>"##);

    // 4 pillar cards
    for (idx, p) in pillars.iter().take(4).enumerate() {
        let x = 28 + idx * 178;
        let fill = if idx == 2 { "#F3F1EC" } else { "#FFFFFF" };
        s.push_str(&format!(
            r##"<rect x="{x}" y="82" width="166" height="162" rx="8" fill="{fill}" stroke="#E2DFD8" stroke-width="1"/>"##
        ));
        s.push_str(&format!(
            r##"<text x="{cx}" y="102" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#7A7770">{label} · {tg}</text>"##,
            cx = x + 83,
            label = xml_escape(&p.label),
            tg = xml_escape(&p.ten_god)
        ));
        s.push_str(&format!(
            r##"<text x="{cx}" y="140" text-anchor="middle" font-family="Songti SC, Noto Serif SC, serif" font-size="28" font-weight="700" fill="{c}">{stem}</text>"##,
            cx = x + 83,
            c = element_accent(&p.stem_element),
            stem = xml_escape(&p.stem)
        ));
        s.push_str(&format!(
            r##"<text x="{cx}" y="178" text-anchor="middle" font-family="Songti SC, Noto Serif SC, serif" font-size="28" font-weight="700" fill="{c}">{branch}</text>"##,
            cx = x + 83,
            c = element_accent(&p.branch_element),
            branch = xml_escape(&p.branch)
        ));
        let hidden = p.hidden_stems.join(" ");
        s.push_str(&format!(
            r##"<text x="{cx}" y="206" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#5A5853">藏干：{h}</text>"##,
            cx = x + 83,
            h = xml_escape(&hidden)
        ));
        s.push_str(&format!(
            r##"<text x="{cx}" y="228" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#8A8780">{ny} · {se}/{be}</text>"##,
            cx = x + 83,
            ny = xml_escape(&p.nayin),
            se = xml_escape(&p.stem_element),
            be = xml_escape(&p.branch_element)
        ));
    }

    // Five-element distribution bar
    s.push_str(r##"<text x="28" y="272" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="12" font-weight="600" fill="#2A2926">五行分布（八字原局）</text>"##);
    let bar_x = 28.0_f64;
    let bar_w = 704.0_f64;
    let total_cnt: f64 = elements
        .iter()
        .map(|e| e.count as f64)
        .sum::<f64>()
        .max(1.0);
    let mut cursor = bar_x;
    for (i, el) in elements.iter().enumerate() {
        if el.count > 0 {
            let w = (el.count as f64 / total_cnt) * bar_w;
            s.push_str(&format!(
                r##"<rect x="{cursor:.1}" y="282" width="{w:.1}" height="10" rx="2" fill="{c}"/>"##,
                c = element_accent(&el.element)
            ));
            cursor += w;
        }
        let lx = 28 + i * 140;
        s.push_str(&format!(
            r##"<circle cx="{cx}" cy="310" r="4" fill="{c}"/><text x="{tx}" y="314" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#4A4945">{el} {cnt}（{pct}%）</text>"##,
            cx = lx + 4,
            tx = lx + 14,
            c = element_accent(&el.element),
            el = xml_escape(&el.element),
            cnt = el.count,
            pct = el.percent
        ));
    }

    // Decade luck strip
    s.push_str(r##"<text x="28" y="344" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="12" font-weight="600" fill="#2A2926">大运流转</text>"##);
    for (idx, d) in decades.iter().take(8).enumerate() {
        let x = 28 + idx * 89;
        s.push_str(&format!(
            r##"<rect x="{x}" y="352" width="81" height="44" rx="6" fill="#FFFFFF" stroke="#E2DFD8" stroke-width="1"/>"##
        ));
        s.push_str(&format!(
            r##"<text x="{cx}" y="370" text-anchor="middle" font-family="Songti SC, Noto Serif SC, serif" font-size="14" font-weight="600" fill="#1F1E1C">{gz}</text>"##,
            cx = x + 40,
            gz = xml_escape(&d.gan_zhi)
        ));
        s.push_str(&format!(
            r##"<text x="{cx}" y="388" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="10" fill="#7A7770">{age}岁 · {yr}</text>"##,
            cx = x + 40,
            age = d.start_age,
            yr = d.start_year
        ));
    }

    s.push_str("</svg>");
    s
}

/// Traditional 4×4 Twelve-Palace square grid SVG (outer ring 12 branches + center summary).
#[allow(clippy::too_many_arguments)]
fn build_palace_svg(
    solar_text: &str,
    lunar_text: &str,
    day_master: &str,
    day_master_element: &str,
    life_palace: &str,
    body_palace: &str,
    fetal_origin: &str,
    palaces: &[PalaceSummaryView],
) -> String {
    // Traditional 4x4 layout: (branch, col, row)
    const CELLS: [(&str, usize, usize); 12] = [
        ("巳", 0, 0),
        ("午", 1, 0),
        ("未", 2, 0),
        ("申", 3, 0),
        ("辰", 0, 1),
        ("酉", 3, 1),
        ("卯", 0, 2),
        ("戌", 3, 2),
        ("寅", 0, 3),
        ("丑", 1, 3),
        ("子", 2, 3),
        ("亥", 3, 3),
    ];

    let mut s = String::with_capacity(4096);
    s.push_str(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="760" height="520" viewBox="0 0 760 520">"##,
    );
    s.push_str(r##"<rect x="0" y="0" width="760" height="520" rx="12" fill="#FAF9F7" stroke="#E5E2DC" stroke-width="1"/>"##);

    let ox = 20usize;
    let oy = 20usize;
    let cw = 180usize;
    let ch = 120usize;

    for (branch, col, row) in CELLS {
        let x = ox + col * cw;
        let y = oy + row * ch;
        let p = palaces.iter().find(|p| p.branch == branch);
        let is_life = p.is_some_and(|p| p.is_life_palace);
        let is_body = p.is_some_and(|p| p.is_body_palace);
        let fill = if is_life {
            "#F2EFE8"
        } else if is_body {
            "#F6F4EF"
        } else {
            "#FFFFFF"
        };
        let stroke = if is_life { "#8C714A" } else { "#DDD9D1" };
        s.push_str(&format!(
            r##"<rect x="{x}" y="{y}" width="{cw}" height="{ch}" fill="{fill}" stroke="{stroke}" stroke-width="1"/>"##
        ));
        if let Some(p) = p {
            s.push_str(&format!(
                r##"<text x="{tx}" y="{ty}" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="13" font-weight="600" fill="#1F1E1C">{name}</text>"##,
                tx = x + 12,
                ty = y + 26,
                name = xml_escape(&p.name)
            ));
            s.push_str(&format!(
                r##"<text x="{tx}" y="{ty}" text-anchor="end" font-family="Songti SC, Noto Serif SC, serif" font-size="13" fill="#6F6D68">{gz}</text>"##,
                tx = x + cw - 12,
                ty = y + 26,
                gz = xml_escape(&p.gan_zhi)
            ));
            if let Some(note) = &p.note {
                s.push_str(&format!(
                    r##"<rect x="{bx}" y="{by}" width="60" height="20" rx="4" fill="#ECE7DC"/><text x="{btx}" y="{bty}" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="10" fill="#5A4B34">{note}</text>"##,
                    bx = x + 12,
                    by = y + ch - 32,
                    btx = x + 42,
                    bty = y + ch - 18,
                    note = xml_escape(note)
                ));
            }
        }
    }

    // Center court (cols 1..3, rows 1..3)
    let cx = ox + cw;
    let cy = oy + ch;
    let center_w = cw * 2;
    let center_h = ch * 2;
    s.push_str(&format!(
        r##"<rect x="{cx}" y="{cy}" width="{center_w}" height="{center_h}" fill="#FAF9F7" stroke="#DDD9D1" stroke-width="1"/>"##
    ));
    let mid_x = cx + center_w / 2;
    s.push_str(&format!(
        r##"<text x="{mid_x}" y="{y}" text-anchor="middle" font-family="Songti SC, Noto Serif SC, serif" font-size="18" font-weight="700" fill="#1F1E1C">十二宫盘</text>"##,
        y = cy + 48
    ));
    s.push_str(&format!(
        r##"<text x="{mid_x}" y="{y}" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="12" fill="#4A4945">{solar}</text>"##,
        y = cy + 80,
        solar = xml_escape(solar_text)
    ));
    s.push_str(&format!(
        r##"<text x="{mid_x}" y="{y}" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#6F6D68">{lunar}</text>"##,
        y = cy + 104,
        lunar = xml_escape(lunar_text)
    ));
    s.push_str(&format!(
        r##"<text x="{mid_x}" y="{y}" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="12" fill="#2A2926">日主 {dm}（{el}） · 命宫 {lp} · 身宫 {bp}</text>"##,
        y = cy + 148,
        dm = xml_escape(day_master),
        el = xml_escape(day_master_element),
        lp = xml_escape(life_palace),
        bp = xml_escape(body_palace)
    ));
    s.push_str(&format!(
        r##"<text x="{mid_x}" y="{y}" text-anchor="middle" font-family="PingFang SC, Noto Sans SC, sans-serif" font-size="11" fill="#7A7770">胎元 {fo} · 仅本人客户端可见</text>"##,
        y = cy + 178,
        fo = xml_escape(fetal_origin)
    ));

    s.push_str("</svg>");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_deterministic_bazi_palaces_and_valid_svg_from_fictitious_profile() {
        // Strictly fictitious test data (AGENTS.md bottom line).
        let profile = validate_birth_input(
            "1992-08-15",
            "10:30",
            "male",
            Some("Asia/Shanghai"),
            Some("示例城"),
        )
        .expect("valid fictitious birth input");

        let chart = compute_bazi(&profile);
        assert_eq!(chart.pillars.len(), 4);
        assert_eq!(chart.pillars[0].label, "年柱");
        assert_eq!(chart.pillars[0].gan_zhi, "壬申");
        assert_eq!(chart.pillars[2].ten_god, "日主");
        assert_eq!(chart.elements.len(), 5);
        assert_eq!(chart.elements.iter().map(|e| e.count).sum::<u32>(), 8);
        assert_eq!(chart.decades.len(), 8);
        assert_eq!(chart.palaces.len(), 12);
        assert_eq!(chart.palaces.iter().filter(|p| p.is_life_palace).count(), 1);
        assert_eq!(chart.palaces.iter().filter(|p| p.is_body_palace).count(), 1);
        assert!(chart.svg_markup.starts_with("<svg "));
        assert!(chart.svg_markup.ends_with("</svg>"));
        assert!(chart.palace_svg_markup.starts_with("<svg "));
        assert!(chart.palace_svg_markup.ends_with("</svg>"));
    }

    #[test]
    fn formats_and_roundtrips_self_yaml() {
        let profile = validate_birth_input("1995-03-21", "08:15", "female", None, None).unwrap();
        let yaml = format_self_yaml(&profile);
        let parsed = parse_self_yaml(&yaml).unwrap().unwrap();
        assert_eq!(parsed.birth_date, "1995-03-21");
        assert_eq!(parsed.birth_time, "08:15");
        assert_eq!(parsed.gender, "female");
    }

    #[test]
    fn preserves_legacy_keys_numeric_timezone_and_rejects_lunar_calendar() {
        let legacy = "measure:\n  quiet: true\nlenses:\n  bazi: true\nbirth:\n  calendar: solar\n  date: '1992-08-15'\n  time: '10:30'\n  gender: male\n  timezone: 8\n  longitude: 121.5\n";
        let parsed = parse_self_yaml(legacy).unwrap().unwrap();
        assert_eq!(parsed.timezone.as_deref(), Some("UTC+8"));

        let updated = validate_birth_input(
            "1995-03-21",
            "08:15",
            "female",
            Some("Asia/Shanghai"),
            Some("示例城"),
        )
        .unwrap();
        let merged = merge_self_yaml(Some(legacy), &updated);
        assert!(merged.contains("measure:"));
        assert!(merged.contains("lenses:"));
        assert!(merged.contains("longitude: 121.5"));
        assert!(merged.contains("1995-03-21"));

        let lunar = "birth:\n  calendar: lunar\n  date: '1992-07-17'\n  time: '10:30'\n";
        assert!(parse_self_yaml(lunar).is_err());
    }

    #[test]
    fn rejects_invalid_dates_and_times() {
        assert!(validate_birth_input("2025-02-30", "10:00", "male", None, None).is_err());
        assert!(validate_birth_input("1992-08-15", "25:00", "male", None, None).is_err());
        assert!(validate_birth_input("1992-08-15", "10:00", "unknown", None, None).is_err());
    }
}
