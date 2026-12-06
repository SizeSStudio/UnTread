// Copied from core/src/birth.ts (core/ is frozen and never imported). Pure: the self.yaml schema and the form share it.

export interface Birth {
  date: string;
  time: string;
  calendar?: "solar" | "lunar";
  leap_month?: boolean;
  gender: "male" | "female";
  place?: string;
  longitude: number;
  timezone?: number;
  birth_time_uncertain?: boolean;
  shichen?: string;
}

export interface CityEntry {
  name: string;
  province?: string;
  lon: number;
  tz?: number;
}

export interface ShichenOption {
  id: string;
  label: string;
  range: string;
  midpoint: string;
}

/** Twelve traditional two-hour blocks (十二时辰) with 24-hour midpoint fallback. */
export const SHICHEN_OPTIONS: readonly ShichenOption[] = [
  { id: "zi", label: "子时", range: "23:00–01:00", midpoint: "00:00" },
  { id: "chou", label: "丑时", range: "01:00–03:00", midpoint: "02:00" },
  { id: "yin", label: "寅时", range: "03:00–05:00", midpoint: "04:00" },
  { id: "mao", label: "卯时", range: "05:00–07:00", midpoint: "06:00" },
  { id: "chen", label: "辰时", range: "07:00–09:00", midpoint: "08:00" },
  { id: "si", label: "巳时", range: "09:00–11:00", midpoint: "10:00" },
  { id: "wu", label: "午时", range: "11:00–13:00", midpoint: "12:00" },
  { id: "wei", label: "未时", range: "13:00–15:00", midpoint: "14:00" },
  { id: "shen", label: "申时", range: "15:00–17:00", midpoint: "16:00" },
  { id: "you", label: "酉时", range: "17:00–19:00", midpoint: "18:00" },
  { id: "xu", label: "戌时", range: "19:00–21:00", midpoint: "20:00" },
  { id: "hai", label: "亥时", range: "21:00–23:00", midpoint: "22:00" },
];

/** for true solar time; picked in the form, or matched by name when only a place is given. tz only when not UTC+8 */
export const CITIES: CityEntry[] = [
  // Original 48 entries preserved verbatim (with province metadata added)
  { name: "北京", province: "北京", lon: 116.407 },
  { name: "上海", province: "上海", lon: 121.474 },
  { name: "天津", province: "天津", lon: 117.2 },
  { name: "重庆", province: "重庆", lon: 106.551 },
  { name: "广州", province: "广东", lon: 113.264 },
  { name: "深圳", province: "广东", lon: 114.058 },
  { name: "杭州", province: "浙江", lon: 120.155 },
  { name: "南京", province: "江苏", lon: 118.797 },
  { name: "苏州", province: "江苏", lon: 120.585 },
  { name: "无锡", province: "江苏", lon: 120.312 },
  { name: "宁波", province: "浙江", lon: 121.55 },
  { name: "温州", province: "浙江", lon: 120.699 },
  { name: "合肥", province: "安徽", lon: 117.227 },
  { name: "福州", province: "福建", lon: 119.296 },
  { name: "厦门", province: "福建", lon: 118.089 },
  { name: "南昌", province: "江西", lon: 115.858 },
  { name: "济南", province: "山东", lon: 117.12 },
  { name: "青岛", province: "山东", lon: 120.383 },
  { name: "郑州", province: "河南", lon: 113.625 },
  { name: "武汉", province: "湖北", lon: 114.305 },
  { name: "长沙", province: "湖南", lon: 112.939 },
  { name: "南宁", province: "广西", lon: 108.366 },
  { name: "海口", province: "海南", lon: 110.199 },
  { name: "成都", province: "四川", lon: 104.066 },
  { name: "贵阳", province: "贵州", lon: 106.63 },
  { name: "昆明", province: "云南", lon: 102.833 },
  { name: "拉萨", province: "西藏", lon: 91.141 },
  { name: "西安", province: "陕西", lon: 108.94 },
  { name: "兰州", province: "甘肃", lon: 103.834 },
  { name: "西宁", province: "青海", lon: 101.778 },
  { name: "银川", province: "宁夏", lon: 106.23 },
  { name: "乌鲁木齐", province: "新疆", lon: 87.617 },
  { name: "呼和浩特", province: "内蒙古", lon: 111.749 },
  { name: "哈尔滨", province: "黑龙江", lon: 126.535 },
  { name: "长春", province: "吉林", lon: 125.323 },
  { name: "沈阳", province: "辽宁", lon: 123.431 },
  { name: "大连", province: "辽宁", lon: 121.615 },
  { name: "石家庄", province: "河北", lon: 114.515 },
  { name: "太原", province: "山西", lon: 112.549 },
  { name: "香港", province: "香港", lon: 114.169 },
  { name: "澳门", province: "澳门", lon: 113.544 },
  { name: "台北", province: "台湾", lon: 121.565 },
  { name: "新加坡", province: "海外", lon: 103.82 },
  { name: "东京", province: "海外", lon: 139.692, tz: 9 },
  { name: "首尔", province: "海外", lon: 126.978, tz: 9 },
  { name: "伦敦", province: "海外", lon: -0.128, tz: 0 },
  { name: "纽约", province: "海外", lon: -74.006, tz: -5 },
  { name: "洛杉矶", province: "海外", lon: -118.244, tz: -8 },

  // Expanded major Chinese prefecture-level cities
  // 广东
  { name: "佛山", province: "广东", lon: 113.121 },
  { name: "东莞", province: "广东", lon: 113.752 },
  { name: "珠海", province: "广东", lon: 113.577 },
  { name: "中山", province: "广东", lon: 113.393 },
  { name: "惠州", province: "广东", lon: 114.416 },
  { name: "汕头", province: "广东", lon: 116.682 },
  { name: "湛江", province: "广东", lon: 110.359 },
  { name: "江门", province: "广东", lon: 113.082 },
  { name: "肇庆", province: "广东", lon: 112.465 },
  { name: "茂名", province: "广东", lon: 110.925 },
  { name: "梅州", province: "广东", lon: 116.122 },
  { name: "潮州", province: "广东", lon: 116.623 },
  // 江苏
  { name: "常州", province: "江苏", lon: 119.974 },
  { name: "南通", province: "江苏", lon: 120.894 },
  { name: "徐州", province: "江苏", lon: 117.284 },
  { name: "扬州", province: "江苏", lon: 119.413 },
  { name: "盐城", province: "江苏", lon: 120.163 },
  { name: "泰州", province: "江苏", lon: 119.923 },
  { name: "镇江", province: "江苏", lon: 119.425 },
  { name: "淮安", province: "江苏", lon: 119.015 },
  { name: "连云港", province: "江苏", lon: 119.222 },
  { name: "宿迁", province: "江苏", lon: 118.275 },
  // 浙江
  { name: "嘉兴", province: "浙江", lon: 120.755 },
  { name: "绍兴", province: "浙江", lon: 120.58 },
  { name: "金华", province: "浙江", lon: 119.647 },
  { name: "台州", province: "浙江", lon: 121.421 },
  { name: "湖州", province: "浙江", lon: 120.087 },
  { name: "舟山", province: "浙江", lon: 122.207 },
  { name: "衢州", province: "浙江", lon: 118.859 },
  { name: "丽水", province: "浙江", lon: 119.923 },
  // 山东
  { name: "烟台", province: "山东", lon: 121.448 },
  { name: "潍坊", province: "山东", lon: 119.162 },
  { name: "临沂", province: "山东", lon: 118.356 },
  { name: "淄博", province: "山东", lon: 118.055 },
  { name: "济宁", province: "山东", lon: 116.587 },
  { name: "威海", province: "山东", lon: 122.12 },
  { name: "泰安", province: "山东", lon: 117.088 },
  { name: "东营", province: "山东", lon: 118.675 },
  { name: "日照", province: "山东", lon: 119.527 },
  { name: "德州", province: "山东", lon: 116.359 },
  { name: "聊城", province: "山东", lon: 115.985 },
  // 福建
  { name: "泉州", province: "福建", lon: 118.676 },
  { name: "漳州", province: "福建", lon: 117.647 },
  { name: "莆田", province: "福建", lon: 119.008 },
  { name: "宁德", province: "福建", lon: 119.548 },
  { name: "龙岩", province: "福建", lon: 117.018 },
  { name: "三明", province: "福建", lon: 117.639 },
  { name: "南平", province: "福建", lon: 118.178 },
  // 安徽
  { name: "芜湖", province: "安徽", lon: 118.433 },
  { name: "蚌埠", province: "安徽", lon: 117.389 },
  { name: "安庆", province: "安徽", lon: 117.064 },
  { name: "马鞍山", province: "安徽", lon: 118.506 },
  { name: "阜阳", province: "安徽", lon: 115.814 },
  { name: "黄山", province: "安徽", lon: 118.338 },
  { name: "滁州", province: "安徽", lon: 118.317 },
  // 江西
  { name: "赣州", province: "江西", lon: 114.934 },
  { name: "九江", province: "江西", lon: 116.001 },
  { name: "上饶", province: "江西", lon: 117.943 },
  { name: "宜春", province: "江西", lon: 114.416 },
  { name: "吉安", province: "江西", lon: 114.993 },
  { name: "景德镇", province: "江西", lon: 117.178 },
  // 河南
  { name: "洛阳", province: "河南", lon: 112.454 },
  { name: "南阳", province: "河南", lon: 112.528 },
  { name: "开封", province: "河南", lon: 114.307 },
  { name: "新乡", province: "河南", lon: 113.927 },
  { name: "安阳", province: "河南", lon: 114.393 },
  { name: "许昌", province: "河南", lon: 113.852 },
  { name: "商丘", province: "河南", lon: 115.656 },
  { name: "信阳", province: "河南", lon: 114.091 },
  // 湖北
  { name: "宜昌", province: "湖北", lon: 111.287 },
  { name: "襄阳", province: "湖北", lon: 112.122 },
  { name: "荆州", province: "湖北", lon: 112.239 },
  { name: "十堰", province: "湖北", lon: 110.798 },
  { name: "黄石", province: "湖北", lon: 115.039 },
  { name: "恩施", province: "湖北", lon: 109.487 },
  // 湖南
  { name: "株洲", province: "湖南", lon: 113.134 },
  { name: "湘潭", province: "湖南", lon: 112.944 },
  { name: "衡阳", province: "湖南", lon: 112.572 },
  { name: "岳阳", province: "湖南", lon: 113.129 },
  { name: "常德", province: "湖南", lon: 111.699 },
  { name: "郴州", province: "湖南", lon: 113.015 },
  { name: "张家界", province: "湖南", lon: 110.479 },
  // 河北
  { name: "唐山", province: "河北", lon: 118.18 },
  { name: "保定", province: "河北", lon: 115.465 },
  { name: "邯郸", province: "河北", lon: 114.539 },
  { name: "秦皇岛", province: "河北", lon: 119.6 },
  { name: "廊坊", province: "河北", lon: 116.684 },
  { name: "沧州", province: "河北", lon: 116.839 },
  { name: "张家口", province: "河北", lon: 114.886 },
  { name: "承德", province: "河北", lon: 117.963 },
  // 山西
  { name: "大同", province: "山西", lon: 113.3 },
  { name: "运城", province: "山西", lon: 111.007 },
  { name: "临汾", province: "山西", lon: 111.52 },
  { name: "长治", province: "山西", lon: 113.116 },
  // 内蒙古
  { name: "包头", province: "内蒙古", lon: 109.84 },
  { name: "鄂尔多斯", province: "内蒙古", lon: 109.781 },
  { name: "赤峰", province: "内蒙古", lon: 118.887 },
  { name: "呼伦贝尔", province: "内蒙古", lon: 119.766 },
  // 东北
  { name: "鞍山", province: "辽宁", lon: 122.995 },
  { name: "抚顺", province: "辽宁", lon: 123.957 },
  { name: "丹东", province: "辽宁", lon: 124.354 },
  { name: "锦州", province: "辽宁", lon: 121.127 },
  { name: "营口", province: "辽宁", lon: 122.235 },
  { name: "吉林", province: "吉林", lon: 126.549 },
  { name: "延吉", province: "吉林", lon: 129.509 },
  { name: "大庆", province: "黑龙江", lon: 125.104 },
  { name: "齐齐哈尔", province: "黑龙江", lon: 123.918 },
  { name: "牡丹江", province: "黑龙江", lon: 129.633 },
  // 广西 / 海南
  { name: "柳州", province: "广西", lon: 109.428 },
  { name: "桂林", province: "广西", lon: 110.299 },
  { name: "北海", province: "广西", lon: 109.12 },
  { name: "玉林", province: "广西", lon: 110.181 },
  { name: "三亚", province: "海南", lon: 109.512 },
  // 四川 / 贵州 / 云南 / 西藏
  { name: "绵阳", province: "四川", lon: 104.679 },
  { name: "德阳", province: "四川", lon: 104.398 },
  { name: "宜宾", province: "四川", lon: 104.643 },
  { name: "南充", province: "四川", lon: 106.111 },
  { name: "泸州", province: "四川", lon: 105.442 },
  { name: "乐山", province: "四川", lon: 103.766 },
  { name: "遵义", province: "贵州", lon: 106.927 },
  { name: "大理", province: "云南", lon: 100.226 },
  { name: "丽江", province: "云南", lon: 100.227 },
  { name: "曲靖", province: "云南", lon: 103.796 },
  { name: "西双版纳", province: "云南", lon: 100.798 },
  { name: "日喀则", province: "西藏", lon: 88.881 },
  // 西北
  { name: "咸阳", province: "陕西", lon: 108.709 },
  { name: "宝鸡", province: "陕西", lon: 107.238 },
  { name: "榆林", province: "陕西", lon: 109.735 },
  { name: "延安", province: "陕西", lon: 109.489 },
  { name: "汉中", province: "陕西", lon: 107.023 },
  { name: "天水", province: "甘肃", lon: 105.725 },
  { name: "酒泉", province: "甘肃", lon: 98.494 },
  { name: "喀什", province: "新疆", lon: 75.99 },
  { name: "伊宁", province: "新疆", lon: 81.324 },
  { name: "库尔勒", province: "新疆", lon: 86.175 },
  // 台湾
  { name: "高雄", province: "台湾", lon: 120.301 },
  { name: "台中", province: "台湾", lon: 120.674 },
  { name: "台南", province: "台湾", lon: 120.227 },
  { name: "新竹", province: "台湾", lon: 120.968 },
  { name: "花莲", province: "台湾", lon: 121.601 },
  // 常见海外城市
  { name: "大阪", province: "海外", lon: 135.502, tz: 9 },
  { name: "京都", province: "海外", lon: 135.768, tz: 9 },
  { name: "釜山", province: "海外", lon: 129.076, tz: 9 },
  { name: "吉隆坡", province: "海外", lon: 101.687 },
  { name: "曼谷", province: "海外", lon: 100.502, tz: 7 },
  { name: "胡志明市", province: "海外", lon: 106.63, tz: 7 },
  { name: "悉尼", province: "海外", lon: 151.209, tz: 10 },
  { name: "墨尔本", province: "海外", lon: 144.963, tz: 10 },
  { name: "奥克兰", province: "海外", lon: 174.763, tz: 12 },
  { name: "旧金山", province: "海外", lon: -122.419, tz: -8 },
  { name: "西雅图", province: "海外", lon: -122.332, tz: -8 },
  { name: "芝加哥", province: "海外", lon: -87.63, tz: -6 },
  { name: "波士顿", province: "海外", lon: -71.059, tz: -5 },
  { name: "温哥华", province: "海外", lon: -123.121, tz: -8 },
  { name: "多伦多", province: "海外", lon: -79.383, tz: -5 },
  { name: "巴黎", province: "海外", lon: 2.352, tz: 1 },
  { name: "柏林", province: "海外", lon: 13.405, tz: 1 },
  { name: "慕尼黑", province: "海外", lon: 11.582, tz: 1 },
  { name: "苏黎世", province: "海外", lon: 8.542, tz: 1 },
  { name: "阿姆斯特丹", province: "海外", lon: 4.904, tz: 1 },
  { name: "迪拜", province: "海外", lon: 55.271, tz: 4 },
];

const CITY_ALIASES: Record<string, string> = {
  beijing: "北京",
  shanghai: "上海",
  tianjin: "天津",
  chongqing: "重庆",
  guangzhou: "广州",
  shenzhen: "深圳",
  hangzhou: "杭州",
  nanjing: "南京",
  suzhou: "苏州",
  chengdu: "成都",
  wuhan: "武汉",
  xian: "西安",
  "xi'an": "西安",
  changsha: "长沙",
  qingdao: "青岛",
  xiamen: "厦门",
  dalian: "大连",
  hongkong: "香港",
  "hong kong": "香港",
  macau: "澳门",
  macao: "澳门",
  taipei: "台北",
  singapore: "新加坡",
  tokyo: "东京",
  seoul: "首尔",
  london: "伦敦",
  newyork: "纽约",
  "new york": "纽约",
  "los angeles": "洛杉矶",
  "san francisco": "旧金山",
  seattle: "西雅图",
  boston: "波士顿",
  chicago: "芝加哥",
  vancouver: "温哥华",
  toronto: "多伦多",
  sydney: "悉尼",
  melbourne: "墨尔本",
  paris: "巴黎",
  berlin: "柏林",
  zurich: "苏黎世",
  dubai: "迪拜",
};

function normalizePlaceName(raw: string): string {
  return raw
    .trim()
    .replace(/\s+/g, " ")
    .replace(/(特别行政区|自治州|自治区|地区|盟|市|省)$/g, "");
}

/** Resolve a place name (exact, stripped suffix, province+city, or common English alias) to a known CityEntry. */
export function resolveCity(place: string | undefined | null): CityEntry | undefined {
  if (!place || typeof place !== "string") return undefined;
  const trimmed = place.trim();
  if (!trimmed) return undefined;
  const exact = CITIES.find((c) => c.name === trimmed);
  if (exact) return exact;

  const lower = trimmed.toLowerCase();
  const aliasTarget = CITY_ALIASES[lower];
  if (aliasTarget) return CITIES.find((c) => c.name === aliasTarget);

  const stripped = normalizePlaceName(trimmed);
  if (stripped) {
    const byStripped = CITIES.find((c) => c.name === stripped);
    if (byStripped) return byStripped;
    // Handle composite strings like "浙江杭州" or "广东省深圳市"
    const contained = CITIES.find((c) => c.name.length >= 2 && stripped.endsWith(c.name));
    if (contained) return contained;
    const anyContained = CITIES.find((c) => c.name.length >= 2 && stripped.includes(c.name));
    if (anyContained) return anyContained;
  }
  return undefined;
}

/** Search cities by Chinese name, province, or common English alias. */
export function searchCities(query: string, limit = 20): CityEntry[] {
  const cap = Math.max(1, Math.min(limit, CITIES.length));
  const q = query.trim();
  if (!q) return CITIES.slice(0, cap);

  const qLower = q.toLowerCase();
  const qStripped = normalizePlaceName(q);
  const aliasName = CITY_ALIASES[qLower];

  const scored: Array<{ city: CityEntry; rank: number; idx: number }> = [];
  for (let i = 0; i < CITIES.length; i++) {
    const city = CITIES[i]!;
    let rank = -1;
    if (city.name === q || city.name === qStripped || city.name === aliasName) rank = 0;
    else if (city.name.startsWith(q) || (qStripped && city.name.startsWith(qStripped))) rank = 1;
    else if (city.name.includes(q) || (qStripped && city.name.includes(qStripped))) rank = 2;
    else if (city.province && (city.province === q || city.province === qStripped || city.province.includes(qStripped || q))) rank = 3;
    else {
      for (const [alias, target] of Object.entries(CITY_ALIASES)) {
        if (target === city.name && alias.includes(qLower)) {
          rank = alias.startsWith(qLower) ? 1 : 2;
          break;
        }
      }
    }
    if (rank >= 0) scored.push({ city, rank, idx: i });
  }
  scored.sort((a, b) => a.rank - b.rank || a.idx - b.idx);
  return scored.slice(0, cap).map((s) => s.city);
}

/** Resolve a shichen id ("chen") or Chinese label ("辰时" / "辰") to its ShichenOption. */
export function resolveShichen(input: string | undefined | null): ShichenOption | undefined {
  if (!input || typeof input !== "string") return undefined;
  const s = input.trim().toLowerCase();
  if (!s) return undefined;
  return SHICHEN_OPTIONS.find(
    (o) => o.id === s || o.label === input.trim() || o.label.slice(0, 1) === input.trim(),
  );
}

const chinese = new Intl.DateTimeFormat("en-u-ca-chinese", { timeZone: "UTC", year: "numeric", month: "numeric", day: "numeric" });

/** lunar → solar "YYYY-MM-DD", undefined when that lunar day does not exist. A lunar year starts Jan 21–Feb 20. */
export function lunarToSolar(year: number, month: number, day: number, leap = false): string | undefined {
  const want = `${month}${leap ? "bis" : ""}`, start = Date.UTC(year, 0, 15);
  for (let i = 0; i < 420; i++) {
    const at = new Date(start + i * 86400_000), p: Record<string, string> = {};
    for (const x of chinese.formatToParts(at)) p[x.type] = x.value;
    if (Number(p.relatedYear) === year && p.month === want && Number(p.day) === day) return at.toISOString().slice(0, 10);
    if (Number(p.relatedYear) > year) return undefined;
  }
  return undefined;
}

function realSolarDate(s: string) {
  const t = Date.parse(`${s}T00:00:00Z`);
  return !Number.isNaN(t) && new Date(t).toISOString().slice(0, 10) === s;
}

/** every problem with a birth block, for the form and the schema; [] means a chart can be built from it */
export function birthIssues(b: any): { path: string; message: string }[] {
  const out: { path: string; message: string }[] = [], bad = (path: string, message: string) => out.push({ path, message });
  const lunar = b?.calendar === "lunar", m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(String(b?.date ?? ""));
  if (b?.calendar !== undefined && b.calendar !== "solar" && !lunar) bad("calendar", "只能是公历或农历");
  if (!m) bad("date", "日期要写成 1990-05-09");
  else {
    const [y, mo, d] = [Number(m[1]), Number(m[2]), Number(m[3])];
    const solar = lunar ? (y >= 1900 && y <= 2100 ? lunarToSolar(y, mo, d, b.leap_month === true) : undefined) : realSolarDate(b.date) ? b.date as string : undefined;
    if (!solar) bad("date", lunar ? `农历没有这一天：${y} 年${b.leap_month ? "闰" : ""}${mo} 月${d} 日` : "公历没有这一天");
    else if (y < 1900) bad("date", "年份太早，排盘只支持 1900 年以后");
    // one day of slack: the server's UTC date can trail the owner's
    else if (solar > new Date(Date.now() + 86400_000).toISOString().slice(0, 10)) bad("date", "出生日期不能在未来");
  }
  if (b?.leap_month !== undefined && typeof b.leap_month !== "boolean") bad("leap_month", "闰月只能是或否");
  if (b?.leap_month === true && !lunar) bad("leap_month", "只有农历才有闰月");
  if (b?.birth_time_uncertain !== undefined && typeof b.birth_time_uncertain !== "boolean") {
    bad("birth_time_uncertain", "出生时间不确定标记只能是或否");
  }
  const shichenOpt = b?.shichen !== undefined && b.shichen !== "" ? resolveShichen(String(b.shichen)) : undefined;
  if (b?.shichen !== undefined && b.shichen !== "" && !shichenOpt) {
    bad("shichen", "时辰不对，请选十二时辰之一（如 子时、辰时）");
  }
  const rawTime = String(b?.time ?? "").trim();
  const hasExplicitTime = rawTime.length > 0;
  if (hasExplicitTime) {
    if (!/^([01]\d|2[0-3]):[0-5]\d$/.test(rawTime)) bad("time", "时间要写成 24 小时制，比如 09:40");
  } else if (!shichenOpt && b?.birth_time_uncertain !== true) {
    bad("time", "时间要写成 24 小时制，比如 09:40");
  }
  if (b?.gender !== "male" && b?.gender !== "female") bad("gender", "排盘需要性别");
  if (typeof b?.longitude !== "number" || !Number.isFinite(b.longitude) || Math.abs(b.longitude) > 180) bad("longitude", "真太阳时需要出生地经度（-180 到 180），选城市或直接填");
  if (b?.timezone !== undefined && (!Number.isInteger(b.timezone) || b.timezone < -12 || b.timezone > 14)) bad("timezone", "时区是 -12 到 14 的整数");
  return out;
}

export const birthReady = (b: unknown): b is Birth => !!b && birthIssues(b).length === 0;

/** Resolve effective HH:MM from explicit time, shichen midpoint, or 12:00 fallback when birth_time_uncertain. */
export function effectiveBirthTime(b: Pick<Birth, "time" | "shichen" | "birth_time_uncertain">): string {
  const t = String(b.time ?? "").trim();
  if (/^([01]\d|2[0-3]):[0-5]\d$/.test(t)) return t;
  const sc = resolveShichen(b.shichen);
  if (sc) return sc.midpoint;
  return "12:00";
}

/** exactly what ziwei-chart build takes; the lens copies these flags instead of converting anything itself */
export function chartInput(b: Birth) {
  const [y = 0, m = 0, d = 0] = b.date.split("-").map(Number);
  const solar = b.calendar === "lunar" ? lunarToSolar(y, m, d, b.leap_month === true)! : b.date;
  const time = effectiveBirthTime(b);
  return {
    datetime: `${solar} ${time}`,
    longitude: b.longitude,
    gender: b.gender,
    timezone: b.timezone ?? 8,
    ...(b.place ? { place: b.place } : {}),
  };
}
