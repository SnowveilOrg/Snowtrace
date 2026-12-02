//! 极简 i18n 层:locales/*.yml 编译期内嵌,LANG 环境变量选 locale,
//! 缺失键回退英文。占位符 {name} 简单字符串替换。
//!
//! 刻意不引入完整 i18n 框架——CLI 字符串量小,YAML 是唯一事实源,
//! AGENTS.md 禁止在代码里硬编码面向用户的句子。

use std::collections::BTreeMap;
use std::sync::OnceLock;

static LOCALES: OnceLock<BTreeMap<String, String>> = OnceLock::new();

fn flatten(prefix: &str, value: &serde_yaml::Value, out: &mut BTreeMap<String, String>) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            for (k, v) in map {
                let key = k.as_str().unwrap_or_default();
                let path = if prefix.is_empty() {
                    key.to_string()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten(&path, v, out);
            }
        }
        serde_yaml::Value::String(s) => {
            out.insert(prefix.to_string(), s.clone());
        }
        _ => {}
    }
}

fn load() -> BTreeMap<String, String> {
    let lang = std::env::var("LANG").unwrap_or_default();
    let zh = lang.starts_with("zh");
    let primary = if zh {
        include_str!("../../../locales/zh-CN.yml")
    } else {
        include_str!("../../../locales/en.yml")
    };
    let mut merged = BTreeMap::new();
    // 英文为回退基底,再覆盖当前 locale
    if let Ok(v) =
        serde_yaml::from_str::<serde_yaml::Value>(include_str!("../../../locales/en.yml"))
    {
        flatten("", &v, &mut merged);
    }
    if zh {
        if let Ok(v) = serde_yaml::from_str::<serde_yaml::Value>(primary) {
            flatten("", &v, &mut merged);
        }
    }
    merged
}

/// 取翻译并替换 {key} 占位符。
pub fn t(key: &str, params: &[(&str, &str)]) -> String {
    let map = LOCALES.get_or_init(load);
    let template = map.get(key).cloned().unwrap_or_else(|| key.to_string());
    let mut out = template;
    for (k, v) in params {
        out = out.replace(&format!("{{{k}}}"), v);
    }
    out
}
