//! Deterministic, zero-network Six-Lines (六爻) hexagram engine backed by `tyme4rs`
//! (DESIGN §参1 / 12 §7.1).
//!
//! Computes primary & transformed hexagrams (本卦 / 变卦), Eight-Palace attribution (八宫),
//! Shi/Ying positions (世/应), Najia stem-branches (纳甲), Six Relatives (六亲), Six Gods (六神),
//! and Xunkong voids (旬空) purely offline with zero external dependencies.

use jiff::tz::TimeZone;
use tyme4rs::tyme::solar::SolarTime;
use tyme4rs::tyme::{Culture, Tyme};
use ut_protocol::api::views::{LiuyaoCastView, LiuyaoLineView};

/// Standard Xiantian trigram index 0..=7:
/// 0=乾(111), 1=兑(110), 2=离(101), 3=震(100), 4=巽(011), 5=坎(010), 6=艮(001), 7=坤(000)
/// Bit encoding (bottom-to-top, bit 0 = bottom line, 1 = Yang, 0 = Yin):
/// 乾=7(111), 兑=3(011? wait: top yin -> bottom=1, mid=1, top=0 => 0b011 = 3).
const TRIGRAM_NAMES: [&str; 8] = ["坤", "震", "坎", "兑", "艮", "离", "巽", "乾"];
// Indexing by 3-bit bottom-to-top binary (bit 0 = line 1, bit 1 = line 2, bit 2 = line 3):
// 0b000 (0) = 坤, 0b001 (1) = 震, 0b010 (2) = 坎, 0b011 (3) = 兑,
// 0b100 (4) = 艮, 0b101 (5) = 离, 0b110 (6) = 巽, 0b111 (7) = 乾.

const TRIGRAM_ELEMENT: [Element; 8] = [
    Element::Earth, // 0: 坤
    Element::Wood,  // 1: 震
    Element::Water, // 2: 坎
    Element::Metal, // 3: 兑
    Element::Earth, // 4: 艮
    Element::Fire,  // 5: 离
    Element::Wood,  // 6: 巽
    Element::Metal, // 7: 乾
];

// Xiantian number (1..=8: 1乾 2兑 3离 4震 5巽 6坎 7艮 8坤) -> 3-bit bottom-to-top mask.
const XIANTIAN_TO_BITS: [u8; 8] = [
    0b111, // 1 乾
    0b011, // 2 兑
    0b101, // 3 离
    0b001, // 4 震
    0b110, // 5 巽
    0b010, // 6 坎
    0b100, // 7 艮
    0b000, // 8 坤
];

/// Full 64-hexagram names indexed by `(upper_bits << 3) | lower_bits` (0..=63).
const HEXAGRAM_NAMES: [&str; 64] = [
    // upper = 0 (坤)
    "坤为地",
    "地雷复",
    "地水师",
    "地泽临",
    "地山谦",
    "地火明夷",
    "地风升",
    "地天泰",
    // upper = 1 (震)
    "雷地豫",
    "震为雷",
    "雷水解",
    "雷泽归妹",
    "雷山小过",
    "雷火丰",
    "雷风恒",
    "雷天大壮",
    // upper = 2 (坎)
    "水地比",
    "水雷屯",
    "坎为水",
    "水泽节",
    "水山蹇",
    "水火既济",
    "水风井",
    "水天需",
    // upper = 3 (兑)
    "泽地萃",
    "泽雷随",
    "泽水困",
    "兑为泽",
    "泽山咸",
    "泽火革",
    "泽风大过",
    "泽天夬",
    // upper = 4 (艮)
    "山地剥",
    "山雷颐",
    "山水蒙",
    "山泽损",
    "艮为山",
    "山火贲",
    "山风蛊",
    "山天大畜",
    // upper = 5 (离)
    "火地晋",
    "火雷噬嗑",
    "火水未济",
    "火泽睽",
    "火山旅",
    "离为火",
    "火风鼎",
    "火天大有",
    // upper = 6 (巽)
    "风地观",
    "风雷益",
    "风水涣",
    "风泽中孚",
    "风山渐",
    "风火家人",
    "巽为风",
    "风天小畜",
    // upper = 7 (乾)
    "天地否",
    "天雷无妄",
    "天水讼",
    "天泽履",
    "天山遁",
    "天火同人",
    "天风姤",
    "乾为天",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Element {
    Wood,
    Fire,
    Earth,
    Metal,
    Water,
}

impl Element {
    const fn cn(self) -> &'static str {
        match self {
            Self::Wood => "木",
            Self::Fire => "火",
            Self::Earth => "土",
            Self::Metal => "金",
            Self::Water => "水",
        }
    }

    const fn generates(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Wood, Self::Fire)
                | (Self::Fire, Self::Earth)
                | (Self::Earth, Self::Metal)
                | (Self::Metal, Self::Water)
                | (Self::Water, Self::Wood)
        )
    }

    const fn overcomes(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Wood, Self::Earth)
                | (Self::Earth, Self::Water)
                | (Self::Water, Self::Fire)
                | (Self::Fire, Self::Metal)
                | (Self::Metal, Self::Wood)
        )
    }

    const fn six_relative(palace: Self, line: Self) -> &'static str {
        if palace as u8 == line as u8 {
            "兄弟"
        } else if palace.generates(line) {
            "子孙"
        } else if line.generates(palace) {
            "父母"
        } else if palace.overcomes(line) {
            "妻财"
        } else {
            "官鬼"
        }
    }
}

const BRANCHES: [&str; 12] = [
    "子", "丑", "寅", "卯", "辰", "巳", "午", "未", "申", "酉", "戌", "亥",
];

const BRANCH_ELEMENT: [Element; 12] = [
    Element::Water, // 子
    Element::Earth, // 丑
    Element::Wood,  // 寅
    Element::Wood,  // 卯
    Element::Earth, // 辰
    Element::Fire,  // 巳
    Element::Fire,  // 午
    Element::Earth, // 未
    Element::Metal, // 申
    Element::Metal, // 酉
    Element::Earth, // 戌
    Element::Water, // 亥
];

const STEMS: [&str; 10] = ["甲", "乙", "丙", "丁", "戊", "己", "庚", "辛", "壬", "癸"];
const SIX_GODS: [&str; 6] = ["青龙", "朱雀", "勾陈", "腾蛇", "白虎", "玄武"];

/// Najia inner/outer stem & branch sequences (3 lines bottom-to-top) per 3-bit trigram.
fn najia_trigram(bits: u8, outer: bool) -> (&'static str, [usize; 3]) {
    // Branch indices into BRANCHES (0=子..11=亥)
    match (bits, outer) {
        (0b111, false) => ("甲", [0, 2, 4]),  // 乾内：子寅辰
        (0b111, true) => ("壬", [6, 8, 10]),  // 乾外：午申戌
        (0b000, false) => ("乙", [7, 5, 3]),  // 坤内：未巳卯
        (0b000, true) => ("癸", [1, 11, 9]),  // 坤外：丑亥酉
        (0b001, false) => ("庚", [0, 2, 4]),  // 震内：子寅辰
        (0b001, true) => ("庚", [6, 8, 10]),  // 震外：午申戌
        (0b110, false) => ("辛", [1, 11, 9]), // 巽内：丑亥酉
        (0b110, true) => ("辛", [7, 5, 3]),   // 巽外：未巳卯
        (0b010, false) => ("戊", [2, 4, 6]),  // 坎内：寅辰午
        (0b010, true) => ("戊", [8, 10, 0]),  // 坎外：申戌子
        (0b101, false) => ("己", [3, 1, 11]), // 离内：卯丑亥
        (0b101, true) => ("己", [9, 7, 5]),   // 离外：酉未巳
        (0b100, false) => ("丙", [4, 6, 8]),  // 艮内：辰午申
        (0b100, true) => ("丙", [10, 0, 2]),  // 艮外：戌子寅
        (0b011, false) => ("丁", [5, 3, 1]),  // 兑内：巳卯丑
        (0b011, true) => ("丁", [11, 9, 7]),  // 兑外：亥酉未
        _ => ("甲", [0, 2, 4]),
    }
}

/// Computes Eight-Palace (`palace_bits`, `shi_line` 1..=6, `ying_line` 1..=6) via standard
/// 京房八宫 rule (flipping lines 1..5 -> 游魂 flip 4 -> 归魂 flip 1..3).
fn palace_and_shi_ying(hex_bits: u8) -> (u8, u8, u8) {
    // Walk all 8 pure palaces (p_bits << 3 | p_bits) and apply the 8 transformations.
    const MASKS: [(u8, u8); 8] = [
        (0b000_000, 6), // 本宫：世在六
        (0b000_001, 1), // 一世：变初
        (0b000_011, 2), // 二世：变初二
        (0b000_111, 3), // 三世：变初二三
        (0b001_111, 4), // 四世：变初二三四
        (0b011_111, 5), // 五世：变初二三四五
        (0b010_111, 4), // 游魂：五世再变四
        (0b010_000, 3), // 归魂：游魂下卦还原
    ];
    for palace in 0..8u8 {
        let pure = (palace << 3) | palace;
        for &(xor_mask, shi) in &MASKS {
            if (pure ^ xor_mask) == hex_bits {
                let ying = ((shi + 2) % 6) + 1;
                return (palace, shi, ying);
            }
        }
    }
    (7, 6, 3)
}

fn six_god_start(day_stem_idx: usize) -> usize {
    match day_stem_idx {
        0 | 1 => 0, // 甲乙起青龙
        2 | 3 => 1, // 丙丁起朱雀
        4 => 2,     // 戊起勾陈
        5 => 3,     // 己起腾蛇
        6 | 7 => 4, // 庚辛起白虎
        _ => 5,     // 壬癸起玄武
    }
}

fn xunkong_branches(day_stem_idx: usize, day_branch_idx: usize) -> String {
    // 旬首地支 = (branch - stem) mod 12; 空亡为前两位 (start + 10, start + 11) mod 12
    let xun_start = (day_branch_idx + 12 - (day_stem_idx % 12)) % 12;
    let v1 = BRANCHES[(xun_start + 10) % 12];
    let v2 = BRANCHES[(xun_start + 11) % 12];
    format!("{v1}{v2}")
}

/// Casts a deterministic Six-Lines hexagram from `method`:
/// - `"time"`: uses `tyme4rs` lunar calendar components (春节-based lunar year/month/day + hour) of `(now_ms, tz)`
/// - `"numbers"`: requires `numbers = Some(&[n1, n2, n3])` with all positive integers (`> 0`)
/// - `"coins"`: requires `coins = Some(&[c1..c6])` where each value is 6 (老阴), 7 (少阳), 8 (少阴), or 9 (老阳)
pub fn cast_liuyao(
    question: &str,
    method: &str,
    numbers: Option<&[u32]>,
    coins: Option<&[u8]>,
    now_ms: i64,
    tz: &TimeZone,
) -> Result<LiuyaoCastView, String> {
    let ts = jiff::Timestamp::from_millisecond(now_ms).map_err(|e| format!("无效时间戳：{e}"))?;
    let zdt = ts.to_zoned_datetime(tz.clone());
    let solar = SolarTime::from_ymd_hms(
        zdt.year() as isize,
        zdt.month() as usize,
        zdt.day() as usize,
        zdt.hour() as usize,
        zdt.minute() as usize,
        zdt.second() as usize,
    );
    let lunar_hour = solar.get_lunar_hour();
    let sc_hour = lunar_hour.get_sixty_cycle_hour();
    let sc_day = sc_hour.get_sixty_cycle_day();
    let day_sc = sc_day.get_sixty_cycle();
    let month_sc = sc_day.get_month();

    let day_stem_idx = day_sc.get_heaven_stem().get_index();
    let day_branch_idx = day_sc.get_earth_branch().get_index();
    let month_branch = month_sc.get_earth_branch().get_name();
    let day_stem_branch = format!(
        "{}{}",
        STEMS[day_stem_idx % 10],
        BRANCHES[day_branch_idx % 12]
    );
    let void_branches = xunkong_branches(day_stem_idx, day_branch_idx);

    let yao_vals: [u8; 6] = match method.trim().to_ascii_lowercase().as_str() {
        "coins" => {
            let slice = coins.ok_or_else(|| "铜钱起卦需要提供 6 爻数值（6/7/8/9）".to_owned())?;
            let arr: [u8; 6] = slice
                .try_into()
                .map_err(|_| "铜钱起卦需要恰好 6 爻数值（6/7/8/9）".to_owned())?;
            if arr.iter().any(|&v| !(6..=9).contains(&v)) {
                return Err("每爻数值必须为 6（老阴）、7（少阳）、8（少阴）或 9（老阳）".into());
            }
            arr
        }
        "numbers" => {
            let slice = numbers.ok_or_else(|| "数字起卦需要提供 3 个正整数".to_owned())?;
            let [n1, n2, n3]: [u32; 3] = slice
                .try_into()
                .map_err(|_| "数字起卦需要恰好提供 3 个正整数".to_owned())?;
            if n1 == 0 || n2 == 0 || n3 == 0 {
                return Err("数字起卦的 3 个数都必须为大于 0 的正整数".into());
            }
            let upper = XIANTIAN_TO_BITS[(n1 as usize - 1) % 8];
            let lower = XIANTIAN_TO_BITS[(n2 as usize - 1) % 8];
            let moving_idx = (n3 as usize - 1) % 6;
            build_yao_from_trigrams(lower, upper, moving_idx)
        }
        "time" | "" => {
            // Consistent lunar convention (梅花易数): align 晚子时 (>= 23:00) rollover with day
            // pillar and use the lunar year's earth branch (春节-based) alongside lunar month/day.
            let raw_lunar_day = lunar_hour.get_lunar_day();
            let lunar_day = if zdt.hour() >= 23 {
                raw_lunar_day.next(1)
            } else {
                raw_lunar_day
            };
            let lunar_year_sc = lunar_day
                .get_lunar_month()
                .get_lunar_year()
                .get_sixty_cycle();
            let y_num = lunar_year_sc.get_earth_branch().get_index() + 1;
            let m_num = lunar_day.get_month().unsigned_abs();
            let d_num = lunar_day.get_day();
            let h_num = sc_hour.get_sixty_cycle().get_earth_branch().get_index() + 1;
            let upper_sum = (y_num + m_num + d_num).max(1);
            let total_sum = (upper_sum + h_num).max(1);
            let upper = XIANTIAN_TO_BITS[(upper_sum - 1) % 8];
            let lower = XIANTIAN_TO_BITS[(total_sum - 1) % 8];
            let moving_idx = (total_sum - 1) % 6;
            build_yao_from_trigrams(lower, upper, moving_idx)
        }
        other => return Err(format!("不支持的六爻起卦方式：{other}")),
    };

    let mut primary_bits: u8 = 0;
    let mut transformed_bits: u8 = 0;
    let mut moving_lines: Vec<u8> = Vec::new();
    for (i, &v) in yao_vals.iter().enumerate() {
        let is_yang = v == 7 || v == 9;
        let moving = v == 6 || v == 9;
        if is_yang {
            primary_bits |= 1 << i;
        }
        let changed_yang = if moving { !is_yang } else { is_yang };
        if changed_yang {
            transformed_bits |= 1 << i;
        }
        if moving {
            moving_lines.push((i + 1) as u8);
        }
    }

    let lower_bits = primary_bits & 0b111;
    let upper_bits = (primary_bits >> 3) & 0b111;
    let primary_name = HEXAGRAM_NAMES[primary_bits as usize].to_owned();
    let transformed_name =
        (!moving_lines.is_empty()).then(|| HEXAGRAM_NAMES[transformed_bits as usize].to_owned());

    let (palace_bits, shi_line, ying_line) = palace_and_shi_ying(primary_bits);
    let palace_elem = TRIGRAM_ELEMENT[palace_bits as usize];
    let palace = format!("{}宫", TRIGRAM_NAMES[palace_bits as usize]);

    let (in_stem, in_branches) = najia_trigram(lower_bits, false);
    let (out_stem, out_branches) = najia_trigram(upper_bits, true);
    let god_start = six_god_start(day_stem_idx);

    let mut lines = Vec::with_capacity(6);
    for (i, &v) in yao_vals.iter().enumerate() {
        let idx = (i + 1) as u8;
        let (stem, branch_idx) = if i < 3 {
            (in_stem, in_branches[i])
        } else {
            (out_stem, out_branches[i - 3])
        };
        let yao_kind = match v {
            9 => "老阳",
            7 => "少阳",
            8 => "少阴",
            _ => "老阴",
        };
        let line_elem = BRANCH_ELEMENT[branch_idx];
        lines.push(LiuyaoLineView {
            index: idx,
            yao_kind: yao_kind.to_owned(),
            moving: v == 6 || v == 9,
            stem_branch: format!("{stem}{}", BRANCHES[branch_idx]),
            six_relative: Element::six_relative(palace_elem, line_elem).to_owned(),
            six_god: SIX_GODS[(god_start + i) % 6].to_owned(),
            is_shi: idx == shi_line,
            is_ying: idx == ying_line,
        });
    }

    let title = match &transformed_name {
        Some(t) => format!("{primary_name} 之 {t}"),
        None => format!("{primary_name}（静卦）"),
    };
    let mov_desc = if moving_lines.is_empty() {
        "无动爻".to_owned()
    } else {
        format!(
            "动爻：第 {} 爻",
            moving_lines
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("、")
        )
    };
    let q_trim = question.trim();
    let summary = format!(
        "问「{q_trim}」得 {title}（{palace}·{}，{month_branch}月 {day_stem_branch}日，旬空{void_branches}，{mov_desc}，世在{shi_line}爻/应在{ying_line}爻）。",
        palace_elem.cn()
    );

    Ok(LiuyaoCastView {
        primary_name,
        transformed_name,
        palace,
        element: palace_elem.cn().to_owned(),
        month_branch,
        day_stem_branch,
        void_branches,
        moving_lines,
        lines,
        summary,
    })
}

fn build_yao_from_trigrams(lower: u8, upper: u8, moving_idx: usize) -> [u8; 6] {
    let mut out = [7u8; 6];
    let bits = (upper << 3) | lower;
    for (i, slot) in out.iter_mut().enumerate() {
        let is_yang = ((bits >> i) & 1) == 1;
        *slot = match (is_yang, i == moving_idx) {
            (true, true) => 9,
            (true, false) => 7,
            (false, true) => 6,
            (false, false) => 8,
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use jiff::civil::datetime;
    use jiff::tz::Offset;

    use super::*;

    fn tz_cn() -> TimeZone {
        TimeZone::fixed(Offset::constant(8))
    }

    #[test]
    fn deterministic_time_and_coin_casts_produce_complete_hexagrams() {
        let tz = tz_cn();
        let ts = tz
            .to_timestamp(datetime(2026, 12, 15, 10, 30, 0, 0))
            .unwrap()
            .as_millisecond();

        let a = cast_liuyao("下周项目推进节奏", "time", None, None, ts, &tz).unwrap();
        let b = cast_liuyao("下周项目推进节奏", "time", None, None, ts, &tz).unwrap();
        assert_eq!(a, b, "same timestamp must cast identically");
        assert_eq!(a.lines.len(), 6);
        assert_eq!(a.lines.iter().filter(|l| l.is_shi).count(), 1);
        assert_eq!(a.lines.iter().filter(|l| l.is_ying).count(), 1);
        assert_eq!(a.moving_lines.len(), 1);
        assert!(a.transformed_name.is_some());

        // Pure Qian static hexagram (all 7s)
        let qian = cast_liuyao("纯乾静卦测试", "coins", None, Some(&[7; 6]), ts, &tz).unwrap();
        assert_eq!(qian.primary_name, "乾为天");
        assert_eq!(qian.transformed_name, None);
        assert_eq!(qian.palace, "乾宫");
        assert_eq!(qian.element, "金");
        assert!(qian.lines[5].is_shi);
        assert!(qian.lines[2].is_ying);

        // Moving line 1 of Qian (9,7,7,7,7,7) -> 天风姤
        let gou = cast_liuyao(
            "乾之姤测试",
            "coins",
            None,
            Some(&[9, 7, 7, 7, 7, 7]),
            ts,
            &tz,
        )
        .unwrap();
        assert_eq!(gou.primary_name, "乾为天");
        assert_eq!(gou.transformed_name.as_deref(), Some("天风姤"));
        assert_eq!(gou.moving_lines, vec![1]);

        // Number casting
        let num = cast_liuyao("数字起卦", "numbers", Some(&[1, 8, 2]), None, ts, &tz).unwrap();
        assert_eq!(num.primary_name, "天地否");
        assert_eq!(num.moving_lines, vec![2]);

        // Validation: zero in numbers and wrong-length arrays must be rejected cleanly
        assert!(cast_liuyao("零测试", "numbers", Some(&[0, 2, 3]), None, ts, &tz).is_err());
        assert!(cast_liuyao("缺数测试", "numbers", Some(&[1, 2]), None, ts, &tz).is_err());
        assert!(cast_liuyao("缺爻测试", "coins", None, Some(&[7, 7, 7]), ts, &tz).is_err());
    }

    #[test]
    fn time_cast_uses_consistent_lunar_year_between_lichun_and_spring_festival() {
        let tz = tz_cn();
        // 2026-02-10 10:00 +08:00 is AFTER 立春 (2026-02-04) and BEFORE 春节 (2026-02-17).
        // Lunar calendar is still 乙巳年 (branch 巳 = 6), 十二月 (12), 廿三 (23), 巳时 (6).
        // Upper: (6 + 12 + 23) = 41 -> 41 % 8 = 1 (乾)
        // Lower: (41 + 6) = 47 -> 47 % 8 = 7 (艮); moving: 47 % 6 = 5.
        // 乾上艮下 = 天山遁! (Whereas mixing 立春 午=7 would yield 42%8=2 兑上坤下 = 泽地萃).
        let ts = tz
            .to_timestamp(datetime(2026, 2, 10, 10, 0, 0, 0))
            .unwrap()
            .as_millisecond();
        let res = cast_liuyao("立春至春节间校验", "time", None, None, ts, &tz).unwrap();
        assert_eq!(res.primary_name, "天山遁");
        assert_eq!(res.moving_lines, vec![5]);

        // 23:30 晚子时 rolls lunar day forward to match the day pillar rollover (next lunar day).
        let late_ts = tz
            .to_timestamp(datetime(2026, 12, 15, 23, 30, 0, 0))
            .unwrap()
            .as_millisecond();
        let early_next_ts = tz
            .to_timestamp(datetime(2026, 12, 16, 0, 30, 0, 0))
            .unwrap()
            .as_millisecond();
        let late = cast_liuyao("晚子时", "time", None, None, late_ts, &tz).unwrap();
        let early = cast_liuyao("早子时", "time", None, None, early_next_ts, &tz).unwrap();
        assert_eq!(
            late.primary_name, early.primary_name,
            "23:30 晚子时 and 00:30 早子时 belong to the same 子时/next lunar day"
        );
        assert_eq!(late.day_stem_branch, early.day_stem_branch);
    }
}
