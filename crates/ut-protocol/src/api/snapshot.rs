//! JSON Schema 快照与「只加不减」检查（12 §7）。
//!
//! `crates/ut-protocol/snapshot.json` 是基线。`cargo test -p ut-protocol` 生成当前 schema，
//! 和基线比：任何窄化（删类型、删字段、删枚举值、改类型、加必填）都失败；
//! 只有加法时也失败，要求带 `UT_SNAPSHOT=update` 重跑把加法写进基线，让变化进 diff 被人看到。
//!
//! 检查对读写两边都按最严的算：字段不许删（老读者要它），也不许新加必填（老写者不给）。

use std::collections::BTreeSet;

use schemars::JsonSchema;
use schemars::generate::{SchemaGenerator, SchemaSettings};
use serde_json::{Map, Value, json};

use crate::api::project::ProjectFile;
use crate::api::roles::RolesFile;
use crate::api::{ClientFrame, HubFrame};
use crate::node::{HubToNode, NodeFrame};

/// 快照格式版本。
pub const SNAPSHOT_FORMAT: u32 = 1;

fn generator() -> SchemaGenerator {
    SchemaSettings::draft2020_12().into_generator()
}

fn root<T: JsonSchema>(g: &mut SchemaGenerator, roots: &mut Map<String, Value>, name: &str) {
    let schema = g.subschema_for::<T>();
    roots.insert(name.to_owned(), schema.to_value());
}

/// 全部线协议和配置文件的 schema：`{ format, roots, $defs }`。
pub fn snapshot() -> Value {
    let mut g = generator();
    let mut roots = Map::new();
    root::<ClientFrame>(&mut g, &mut roots, "api.ClientFrame");
    root::<HubFrame>(&mut g, &mut roots, "api.HubFrame");
    root::<NodeFrame>(&mut g, &mut roots, "node.NodeFrame");
    root::<HubToNode>(&mut g, &mut roots, "node.HubToNode");
    root::<RolesFile>(&mut g, &mut roots, "config.RolesFile");
    root::<ProjectFile>(&mut g, &mut roots, "config.ProjectFile");
    let defs = g.take_definitions(true);
    canonical(json!({ "format": SNAPSHOT_FORMAT, "roots": roots, "$defs": defs }))
}

/// 单个配置文件的独立 schema（写进 `docs/tech/v030/*.schema.json`）。
pub fn config_schema<T: JsonSchema>() -> Value {
    canonical(generator().into_root_schema_for::<T>().to_value())
}

/// 对象键按字典序重排。别的 crate（如 ACP SDK）会给 `serde_json` 打开 `preserve_order`，
/// workspace 里 feature 合并后 `Map` 改成按插入顺序，基线文本就会随依赖图变；排好序才稳定。
fn canonical(v: Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut entries: Vec<(String, Value)> = m.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, canonical(v)))
                    .collect(),
            )
        }
        Value::Array(a) => Value::Array(a.into_iter().map(canonical).collect()),
        other => other,
    }
}

/// 比较两份快照，返回窄化处；空 = 只加或没变。
///
/// 两种输入：线协议快照 `{ roots, $defs }`，和独立的配置 schema（根本身就是一个对象 schema，
/// 外加 `$defs`）。后者没有 `roots`，根对象自己也要比，否则改顶层字段查不出来。
pub fn narrowings(old: &Value, new: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    if old.get("roots").is_none() {
        let strip = |v: &Value| {
            let mut v = v.clone();
            if let Some(m) = v.as_object_mut() {
                m.remove("$defs");
            }
            v
        };
        check(&strip(old), &strip(new), "<root>", &mut errs);
    }
    for section in ["roots", "$defs"] {
        let (Some(o), n) = (
            old.get(section).and_then(Value::as_object),
            new.get(section),
        ) else {
            continue;
        };
        let n = n.and_then(Value::as_object);
        for (name, os) in o {
            let path = format!("{section}/{name}");
            match n.and_then(|n| n.get(name)) {
                Some(ns) => check(os, ns, &path, &mut errs),
                None => errs.push(format!("{path}: 被删除")),
            }
        }
    }
    errs
}

/// 只影响文档、不影响线上形状的关键字。
const IGNORED: &[&str] = &[
    "description",
    "title",
    "default",
    "examples",
    "$schema",
    "deprecated",
];

fn type_set(s: &Value) -> Option<BTreeSet<String>> {
    match s.get("type")? {
        Value::String(t) => Some(BTreeSet::from([t.clone()])),
        Value::Array(ts) => Some(
            ts.iter()
                .filter_map(|t| t.as_str().map(str::to_owned))
                .collect(),
        ),
        _ => None,
    }
}

/// 把 `enum`、`const`、以及每一支都只是取值的 `oneOf` / `anyOf` 展平成一个值集。
/// schemars 对同一个枚举会按有没有注释分组输出，三种写法要能互相比。
fn flat_values(s: &Value) -> Option<Vec<Value>> {
    let m = s.as_object()?;
    if let Some(Value::Array(vs)) = m.get("enum") {
        return Some(vs.clone());
    }
    if let Some(c) = m.get("const") {
        return Some(vec![c.clone()]);
    }
    let branches = m.get("oneOf").or_else(|| m.get("anyOf"))?.as_array()?;
    let mut all = Vec::new();
    for b in branches {
        if b.get("properties").is_some() || b.get("$ref").is_some() {
            return None;
        }
        all.extend(flat_values(b)?);
    }
    Some(all)
}

fn json_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// 新 schema 是否还接受旧枚举里的值 `v`（新 schema 不是纯取值集合时用）。
/// 认不准的（引用、对象）按不接受算：宁可误报让人看一眼，也不漏。
fn admits(s: &Value, v: &Value) -> bool {
    let Some(m) = s.as_object() else {
        return s.as_bool().unwrap_or(false);
    };
    if let Some(vs) = flat_values(s) {
        return vs.contains(v);
    }
    if let Some(bs) = m
        .get("oneOf")
        .or_else(|| m.get("anyOf"))
        .and_then(Value::as_array)
    {
        return bs.iter().any(|b| admits(b, v));
    }
    if m.contains_key("$ref") || m.contains_key("properties") {
        return false;
    }
    match type_set(s) {
        None => true,
        Some(ts) => {
            let t = json_type(v);
            ts.contains(t) || (t == "integer" && ts.contains("number"))
        }
    }
}

fn str_set(s: &Value, key: &str) -> BTreeSet<String> {
    s.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn compatible(old: &Value, new: &Value) -> bool {
    let mut e = Vec::new();
    check(old, new, "", &mut e);
    e.is_empty()
}

/// `new` 必须接受 `old` 接受的一切，且不多要求任何东西。
fn check(old: &Value, new: &Value, path: &str, errs: &mut Vec<String>) {
    // `true` / `{}` 接受一切；只有新的也是这样才算没窄化。
    let accepts_all = |v: &Value| match v {
        Value::Bool(b) => *b,
        Value::Object(m) => m.keys().all(|k| IGNORED.contains(&k.as_str())),
        _ => false,
    };
    if accepts_all(new) {
        return;
    }
    if accepts_all(old) {
        errs.push(format!("{path}: 原来接受任意值，现在有了约束"));
        return;
    }
    let (Some(o), Some(n)) = (old.as_object(), new.as_object()) else {
        if old != new {
            errs.push(format!("{path}: schema 形状变了"));
        }
        return;
    };

    // 带标签的枚举变体是 `{ $ref, properties: { t: { const } }, required }`：引用旁边的
    // 同级关键字也是约束，比完引用还要接着比，否则改标签名会通过。
    if let Some(r) = o.get("$ref")
        && n.get("$ref") != Some(r)
    {
        errs.push(format!("{path}: 引用从 {r} 变成 {:?}", n.get("$ref")));
    }

    if let Some(ot) = type_set(old) {
        match type_set(new) {
            Some(nt) if ot.is_subset(&nt) => {}
            // integer ⊂ number
            Some(nt)
                if ot
                    .iter()
                    .all(|t| nt.contains(t) || (t == "integer" && nt.contains("number"))) => {}
            Some(nt) => errs.push(format!("{path}: 类型 {ot:?} → {nt:?}")),
            None if n.contains_key("anyOf") || n.contains_key("oneOf") => {}
            None => errs.push(format!("{path}: 类型约束变了")),
        }
    }

    // 取值集合：`enum` / `const` / 纯取值的 `oneOf` 统一展平再比，写法换了也查得出删值。
    let values_compared = match (flat_values(old), flat_values(new)) {
        (Some(ov), Some(nv)) => {
            for v in ov.iter().filter(|v| !nv.contains(v)) {
                errs.push(format!("{path}: 枚举值 {v} 被删除"));
            }
            true
        }
        (Some(ov), None) => {
            for v in ov.iter().filter(|v| !admits(new, v)) {
                errs.push(format!("{path}: 枚举值 {v} 不再被接受"));
            }
            true
        }
        (None, Some(_)) => {
            errs.push(format!("{path}: 新加了枚举约束"));
            true
        }
        (None, None) => false,
    };

    if o.get("format") != n.get("format") && o.contains_key("format") {
        errs.push(format!(
            "{path}: format {:?} → {:?}",
            o.get("format"),
            n.get("format")
        ));
    }
    for key in ["minimum", "exclusiveMinimum"] {
        if let (Some(a), Some(b)) = (
            o.get(key).and_then(Value::as_f64),
            n.get(key).and_then(Value::as_f64),
        ) {
            if b > a {
                errs.push(format!("{path}: {key} {a} → {b}"));
            }
        } else if n.contains_key(key) && !o.contains_key(key) {
            errs.push(format!("{path}: 新加了 {key}"));
        }
    }
    for key in ["maximum", "exclusiveMaximum"] {
        if let (Some(a), Some(b)) = (
            o.get(key).and_then(Value::as_f64),
            n.get(key).and_then(Value::as_f64),
        ) {
            if b < a {
                errs.push(format!("{path}: {key} {a} → {b}"));
            }
        } else if n.contains_key(key) && !o.contains_key(key) {
            errs.push(format!("{path}: 新加了 {key}"));
        }
    }

    // 对象：字段不删、必填集合不变、额外字段不收紧。
    let empty = Map::new();
    let op = o
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let np = n
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    for (k, os) in op {
        match np.get(k) {
            Some(ns) => check(os, ns, &format!("{path}.{k}"), errs),
            None => errs.push(format!("{path}.{k}: 字段被删除")),
        }
    }
    let (or, nr) = (str_set(old, "required"), str_set(new, "required"));
    for k in nr.difference(&or) {
        errs.push(format!("{path}.{k}: 新加了必填（新字段要可选或带默认）"));
    }
    for k in or.difference(&nr) {
        errs.push(format!("{path}.{k}: 必填变可选（老读者依赖它）"));
    }
    match (o.get("additionalProperties"), n.get("additionalProperties")) {
        (None | Some(Value::Bool(true)), Some(Value::Bool(false))) => {
            errs.push(format!("{path}: 不再接受额外字段"));
        }
        (Some(a), Some(b)) if a.is_object() => check(a, b, &format!("{path}{{*}}"), errs),
        _ => {}
    }

    for key in ["items", "propertyNames"] {
        if let (Some(oi), Some(ni)) = (o.get(key), n.get(key)) {
            check(oi, ni, &format!("{path}[{key}]"), errs);
        }
    }

    // 纯取值的组合已经按值集比过（补一句注释导致的重新分组不算窄化）。
    if values_compared {
        return;
    }

    // 组合：每个旧分支都要在新的里找到一个兼容分支。新加分支 = 加法。
    for key in ["oneOf", "anyOf"] {
        let Some(obr) = o.get(key).and_then(Value::as_array) else {
            continue;
        };
        let nbr: Vec<&Value> = ["oneOf", "anyOf"]
            .iter()
            .filter_map(|k| n.get(*k).and_then(Value::as_array))
            .flatten()
            .collect();
        for (i, ob) in obr.iter().enumerate() {
            if !nbr.iter().any(|nb| compatible(ob, nb)) {
                errs.push(format!("{path}[{key}#{i}]: 这个分支没有了或被收窄"));
            }
        }
    }
    if let Some(oa) = o.get("allOf").and_then(Value::as_array) {
        let na = n.get("allOf").and_then(Value::as_array);
        for (i, os) in oa.iter().enumerate() {
            match na.and_then(|na| na.get(i)) {
                Some(ns) => check(os, ns, &format!("{path}[allOf#{i}]"), errs),
                None => errs.push(format!("{path}[allOf#{i}]: 被删除")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap(def: Value) -> Value {
        json!({ "roots": {}, "$defs": { "T": def } })
    }

    #[test]
    fn adding_optional_field_and_variant_is_widening() {
        let old = wrap(json!({
            "type": "object",
            "properties": { "a": { "type": "string" }, "k": { "type": "string", "enum": ["x"] } },
            "required": ["a", "k"]
        }));
        let new = wrap(json!({
            "type": "object",
            "properties": {
                "a": { "type": "string" },
                "b": { "type": ["integer", "null"] },
                "k": { "type": "string", "enum": ["x", "y"] }
            },
            "required": ["a", "k"]
        }));
        assert!(narrowings(&old, &new).is_empty());
    }

    #[test]
    fn narrowing_is_caught() {
        let old = wrap(json!({
            "type": "object",
            "properties": { "a": { "type": "string" }, "k": { "enum": ["x", "y"] }, "n": { "type": "integer", "format": "uint32", "minimum": 0 } },
            "required": ["a"]
        }));
        let cases = [
            // 删字段
            json!({ "type": "object", "properties": { "k": { "enum": ["x", "y"] }, "n": { "type": "integer", "format": "uint32", "minimum": 0 } }, "required": [] }),
            // 删枚举值
            json!({ "type": "object", "properties": { "a": { "type": "string" }, "k": { "enum": ["x"] }, "n": { "type": "integer", "format": "uint32", "minimum": 0 } }, "required": ["a"] }),
            // 加必填
            json!({ "type": "object", "properties": { "a": { "type": "string" }, "k": { "enum": ["x", "y"] }, "n": { "type": "integer", "format": "uint32", "minimum": 0 }, "z": { "type": "string" } }, "required": ["a", "z"] }),
            // 改类型
            json!({ "type": "object", "properties": { "a": { "type": "integer" }, "k": { "enum": ["x", "y"] }, "n": { "type": "integer", "format": "uint32", "minimum": 0 } }, "required": ["a"] }),
            // 改 format（u32 → u16）
            json!({ "type": "object", "properties": { "a": { "type": "string" }, "k": { "enum": ["x", "y"] }, "n": { "type": "integer", "format": "uint16", "minimum": 0, "maximum": 65535 } }, "required": ["a"] }),
            // 不再接受额外字段
            json!({ "type": "object", "properties": { "a": { "type": "string" }, "k": { "enum": ["x", "y"] }, "n": { "type": "integer", "format": "uint32", "minimum": 0 } }, "required": ["a"], "additionalProperties": false }),
        ];
        for (i, case) in cases.into_iter().enumerate() {
            assert!(
                !narrowings(&old, &wrap(case)).is_empty(),
                "case {i} 应判为窄化"
            );
        }
        // 删整个类型
        assert!(!narrowings(&old, &json!({ "roots": {}, "$defs": {} })).is_empty());
    }

    #[test]
    fn regrouping_enum_values_is_not_narrowing() {
        let old = wrap(json!({ "oneOf": [
            { "type": "string", "enum": ["a", "b", "c"] },
            { "type": "string", "const": "d", "description": "x" }
        ] }));
        let regrouped = wrap(json!({ "oneOf": [
            { "type": "string", "enum": ["a", "c"] },
            { "type": "string", "const": "b", "description": "补了注释" },
            { "type": "string", "const": "d", "description": "x" },
            { "type": "string", "const": "e" }
        ] }));
        assert!(narrowings(&old, &regrouped).is_empty());
        let dropped = wrap(json!({ "oneOf": [{ "type": "string", "enum": ["a", "c", "d"] }] }));
        assert!(!narrowings(&old, &dropped).is_empty());
    }

    /// 回归：`$ref` 旁边的同级 `properties` / `required` 也要比。
    #[test]
    fn ref_siblings_are_checked() {
        let variant = |tag: &str| {
            json!({ "oneOf": [{
            "$ref": "#/$defs/Body",
            "type": "object",
            "properties": { "t": { "type": "string", "const": tag } },
            "required": ["t"]
        }] })
        };
        let old = wrap(variant("hello"));
        assert!(narrowings(&old, &old).is_empty());
        assert!(!narrowings(&old, &wrap(variant("hi"))).is_empty());
        let mut extra_required = variant("hello");
        extra_required["oneOf"][0]["required"] = json!(["t", "x"]);
        assert!(!narrowings(&old, &wrap(extra_required)).is_empty());
    }

    /// 回归：`enum` 改写成 `oneOf` 时删掉的值要查出来；值都在则不算窄化。
    #[test]
    fn enum_rewritten_as_one_of_is_compared_by_values() {
        let old = wrap(json!({ "type": "string", "enum": ["a", "b", "c"] }));
        let same = wrap(json!({ "oneOf": [
            { "type": "string", "enum": ["a", "c"] },
            { "type": "string", "const": "b", "description": "补了注释" }
        ] }));
        assert!(narrowings(&old, &same).is_empty());
        let dropped = wrap(json!({ "oneOf": [
            { "type": "string", "enum": ["a"] },
            { "type": "string", "const": "b", "description": "补了注释" }
        ] }));
        assert!(!narrowings(&old, &dropped).is_empty());
        // 反过来：oneOf 收成 enum 时删值也要查出来。
        assert!(
            !narrowings(
                &same,
                &wrap(json!({ "type": "string", "enum": ["a", "b"] }))
            )
            .is_empty()
        );
    }

    /// 回归：独立的配置 schema 没有 `roots`，根对象自己也要比。
    #[test]
    fn standalone_root_schema_is_checked() {
        let old = json!({
            "type": "object",
            "properties": { "version": { "type": "integer" }, "name": { "type": "string" } },
            "required": ["version"],
            "additionalProperties": false,
            "$defs": {}
        });
        assert!(narrowings(&old, &old).is_empty());
        let removed = json!({
            "type": "object",
            "properties": { "version": { "type": "integer" } },
            "required": ["version"],
            "additionalProperties": false,
            "$defs": {}
        });
        assert!(!narrowings(&old, &removed).is_empty());
        let retyped = json!({
            "type": "object",
            "properties": { "version": { "type": "string" }, "name": { "type": "string" } },
            "required": ["version"],
            "additionalProperties": false,
            "$defs": {}
        });
        assert!(!narrowings(&old, &retyped).is_empty());
    }

    #[test]
    fn removing_tagged_variant_is_caught() {
        let v = |tag: &str| json!({ "type": "object", "properties": { "t": { "type": "string", "const": tag } }, "required": ["t"] });
        let old = wrap(json!({ "oneOf": [v("a"), v("b")] }));
        assert!(narrowings(&old, &wrap(json!({ "oneOf": [v("a"), v("b"), v("c")] }))).is_empty());
        assert!(!narrowings(&old, &wrap(json!({ "oneOf": [v("a")] }))).is_empty());
    }
}
