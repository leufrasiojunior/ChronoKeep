//! Statistics and achievements synchronization for managed and non-Steam games.
//! Handles serialization, monotonic merge, Steam native BKV export/import,
//! localconfig.vdf updating, and librarycache.json reconciliation.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct AchievementUnlockRecord {
    pub id: String,
    #[serde(default)]
    pub stat_id: u32,
    #[serde(default)]
    pub bit: u32,
    pub unlocked: bool,
    #[serde(default)]
    pub unlock_time: u64,
    #[serde(default)]
    pub manual_override: bool,
    #[serde(default)]
    pub manual_updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct StatRecord {
    pub stat_id: u32,
    pub value: u32,
    #[serde(default)]
    pub is_float: bool,
    #[serde(default)]
    pub manual_override: bool,
    #[serde(default)]
    pub manual_updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GameStatsData {
    pub app_id: u32,
    pub account_id: u32,
    #[serde(default)]
    pub playtime_minutes: u64,
    #[serde(default)]
    pub playtime_windows: u64,
    #[serde(default)]
    pub last_played_ts: u64,
    #[serde(default)]
    pub stats: Vec<StatRecord>,
    #[serde(default)]
    pub achievements: Vec<AchievementUnlockRecord>,
    #[serde(default)]
    pub schema_b64: Option<String>,
    #[serde(default)]
    pub raw_user_game_stats_b64: Option<String>,
    #[serde(default)]
    pub librarycache_achievements_b64: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub manual_revision: u64,
    #[serde(default)]
    pub stats_bin_mtime: u64,
}

impl GameStatsData {
    pub fn merge_with(&mut self, other: &GameStatsData) {
        let self_obs_ts = self.stats_bin_mtime.max(self.last_played_ts);
        let other_obs_ts = other.stats_bin_mtime.max(other.last_played_ts);

        self.playtime_minutes = self.playtime_minutes.max(other.playtime_minutes);
        self.playtime_windows = self.playtime_windows.max(other.playtime_windows);
        self.last_played_ts = self.last_played_ts.max(other.last_played_ts);
        self.stats_bin_mtime = self.stats_bin_mtime.max(other.stats_bin_mtime);
        self.updated_at = self.updated_at.max(other.updated_at);

        // Merge achievements: LWW for authoritative manual edits, monotonic for normal gameplay
        let mut ach_map: HashMap<String, AchievementUnlockRecord> = HashMap::new();
        for a in &self.achievements {
            ach_map.insert(a.id.clone(), a.clone());
        }
        for a in &other.achievements {
            match ach_map.get_mut(&a.id) {
                Some(existing) => {
                    let existing_has_manual_ts = existing.manual_updated_at > 0;
                    let a_has_manual_ts = a.manual_updated_at > 0;

                    if existing_has_manual_ts && a_has_manual_ts {
                        // Case A: Both sides have manual timestamps -> LWW (higher timestamp wins)
                        if a.manual_updated_at > existing.manual_updated_at {
                            existing.unlocked = a.unlocked;
                            existing.unlock_time = a.unlock_time;
                            existing.manual_override = a.manual_override;
                            existing.manual_updated_at = a.manual_updated_at;
                        }
                    } else if a.manual_override && a_has_manual_ts {
                        // Case B: Only `a` has an authoritative manual override
                        if !a.unlocked {
                            if existing.unlocked && existing.unlock_time > a.manual_updated_at {
                                // Re-unlocked in-game strictly after the manual lock
                                existing.manual_updated_at = a.manual_updated_at;
                                existing.manual_override = false;
                            } else {
                                existing.unlocked = false;
                                existing.unlock_time = 0;
                                existing.manual_override = true;
                                existing.manual_updated_at = a.manual_updated_at;
                            }
                        } else {
                            existing.unlocked = true;
                            if a.unlock_time > 0 {
                                existing.unlock_time = a.unlock_time;
                            }
                            existing.manual_override = true;
                            existing.manual_updated_at = a.manual_updated_at;
                        }
                    } else if existing.manual_override && existing_has_manual_ts {
                        // Case C: Only `existing` has an authoritative manual override
                        if !existing.unlocked {
                            if a.unlocked && a.unlock_time > existing.manual_updated_at {
                                // Re-unlocked in-game strictly after the manual lock
                                existing.unlocked = true;
                                existing.unlock_time = a.unlock_time;
                                existing.manual_override = false;
                            }
                        }
                        // If existing.unlocked && existing.manual_override -> stays unlocked
                    } else {
                        // Case D: Neither side is an active manual override -> classic monotonic merge
                        if a.unlocked && !existing.unlocked {
                            existing.unlocked = true;
                            existing.unlock_time = a.unlock_time;
                        } else if a.unlocked && existing.unlocked {
                            if existing.unlock_time == 0 {
                                existing.unlock_time = a.unlock_time;
                            } else if a.unlock_time > 0 {
                                existing.unlock_time = existing.unlock_time.min(a.unlock_time);
                            }
                        }
                        if a.manual_updated_at > existing.manual_updated_at {
                            existing.manual_updated_at = a.manual_updated_at;
                        }
                    }

                    if existing.stat_id == 0 && a.stat_id > 0 {
                        existing.stat_id = a.stat_id;
                    }
                    if existing.bit == 0 && a.bit > 0 {
                        existing.bit = a.bit;
                    }
                }
                None => {
                    ach_map.insert(a.id.clone(), a.clone());
                }
            }
        }
        self.achievements = ach_map.into_values().collect();
        self.achievements.sort_by(|a, b| a.id.cmp(&b.id));

        // Merge stats: LWW for authoritative manual edits/resets, typed monotonic (f32/i32) otherwise
        let mut stat_map: HashMap<u32, StatRecord> = HashMap::new();
        for s in &self.stats {
            stat_map.insert(s.stat_id, s.clone());
        }
        for s in &other.stats {
            match stat_map.get_mut(&s.stat_id) {
                Some(existing) => {
                    let existing_has_manual_ts = existing.manual_updated_at > 0;
                    let other_has_manual_ts = s.manual_updated_at > 0;

                    if existing_has_manual_ts && other_has_manual_ts {
                        // Case A: Both sides have manual timestamps -> LWW (higher timestamp wins)
                        if s.manual_updated_at > existing.manual_updated_at {
                            existing.value = s.value;
                            existing.is_float = s.is_float;
                            existing.manual_override = s.manual_override;
                            existing.manual_updated_at = s.manual_updated_at;
                        }
                    } else if s.manual_override && other_has_manual_ts {
                        // Case B: Only `other` has an authoritative manual override
                        if self_obs_ts > s.manual_updated_at {
                            // Local gameplay happened strictly after the manual edit/reset -> unfreeze stat
                            existing.manual_override = false;
                            existing.manual_updated_at = s.manual_updated_at;
                        } else {
                            existing.value = s.value;
                            existing.is_float = s.is_float;
                            existing.manual_override = true;
                            existing.manual_updated_at = s.manual_updated_at;
                        }
                    } else if existing.manual_override && existing_has_manual_ts {
                        // Case C: Only `existing` has an authoritative manual override
                        if other_obs_ts > existing.manual_updated_at {
                            // Gameplay in `other` happened strictly after the manual edit/reset -> unfreeze stat
                            existing.value = s.value;
                            existing.is_float = s.is_float;
                            existing.manual_override = false;
                        }
                    } else {
                        // Case D: Neither side is an active manual override -> typed monotonic merge
                        let is_float = existing.is_float || s.is_float;
                        if is_float {
                            let a = f32::from_bits(existing.value);
                            let b = f32::from_bits(s.value);
                            if b.is_finite() && (!a.is_finite() || b > a) {
                                existing.value = s.value;
                            }
                            existing.is_float = true;
                        } else {
                            existing.value = (existing.value as i32).max(s.value as i32) as u32;
                        }
                        existing.manual_updated_at =
                            existing.manual_updated_at.max(s.manual_updated_at);
                    }
                }
                None => {
                    stat_map.insert(s.stat_id, s.clone());
                }
            }
        }
        self.stats = stat_map.into_values().collect();
        self.stats.sort_by_key(|s| s.stat_id);

        if self.schema_b64.is_none() && other.schema_b64.is_some() {
            self.schema_b64 = other.schema_b64.clone();
        }
        if other.manual_revision > self.manual_revision {
            self.manual_revision = other.manual_revision;
            let self_gameplay_newer = self_obs_ts > other.manual_revision;
            if !self_gameplay_newer || self.raw_user_game_stats_b64.is_none() {
                if other.raw_user_game_stats_b64.is_some() {
                    self.raw_user_game_stats_b64 = other.raw_user_game_stats_b64.clone();
                }
            }
            if !self_gameplay_newer || self.librarycache_achievements_b64.is_none() {
                if other.librarycache_achievements_b64.is_some() {
                    self.librarycache_achievements_b64 = other.librarycache_achievements_b64.clone();
                }
            }
        } else if self.manual_revision > 0 && other_obs_ts > self.manual_revision {
            // Newer in-game session after manual_revision -> allow advancing BKV & librarycache
            if other.raw_user_game_stats_b64.is_some() {
                self.raw_user_game_stats_b64 = other.raw_user_game_stats_b64.clone();
            }
            if other.librarycache_achievements_b64.is_some() {
                self.librarycache_achievements_b64 = other.librarycache_achievements_b64.clone();
            }
        } else {
            if self.raw_user_game_stats_b64.is_none() && other.raw_user_game_stats_b64.is_some() {
                self.raw_user_game_stats_b64 = other.raw_user_game_stats_b64.clone();
            }
            if self.librarycache_achievements_b64.is_none()
                && other.librarycache_achievements_b64.is_some()
            {
                self.librarycache_achievements_b64 = other.librarycache_achievements_b64.clone();
            }
        }
    }

    /// Computes a deterministic SHA-256 hex digest of the meaningful stats content,
    /// normalizing `achievements` (sorted by `id`) and `stats` (sorted by `stat_id`)
    /// and excluding volatile timestamps (`updated_at`, `stats_bin_mtime`).
    pub fn canonical_content_sha256(&self) -> String {
        let mut normalized = self.clone();
        normalized.updated_at = 0;
        normalized.stats_bin_mtime = 0;
        normalized.achievements.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.stat_id.cmp(&b.stat_id))
                .then_with(|| a.bit.cmp(&b.bit))
                .then_with(|| a.unlocked.cmp(&b.unlocked))
                .then_with(|| a.unlock_time.cmp(&b.unlock_time))
        });
        normalized
            .stats
            .sort_by(|a, b| a.stat_id.cmp(&b.stat_id).then_with(|| a.value.cmp(&b.value)));
        let bytes = serde_json::to_vec(&normalized).unwrap_or_default();
        cr_proto::sha256::sha256_hex(&bytes)
    }

    /// Returns `true` when two `GameStatsData` records carry identical canonical content
    /// (ignoring `updated_at` and vector ordering).
    pub fn has_same_canonical_content(&self, other: &GameStatsData) -> bool {
        self.canonical_content_sha256() == other.canonical_content_sha256()
    }
}

/// Complete Valve Binary KeyValues (KV1 / BKV) AST value.
#[derive(Debug, Clone, PartialEq)]
pub enum KvValue {
    Object(Vec<KvNode>),
    Str(String),
    Int32(i32),
    Float32(f32),
    Pointer(u32),
    WString(Vec<u16>),
    Color(u32),
    UInt64(u64),
}

#[derive(Debug, Clone, PartialEq)]
pub struct KvNode {
    pub name: String,
    pub value: KvValue,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StatValueType {
    Integer,
    Float,
    AverageRate,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StatDefinition {
    pub stat_id: u32,
    pub api_name: String,
    pub display_name: String,
    pub stat_type: StatValueType,
    pub min_val: Option<f64>,
    pub max_val: Option<f64>,
    pub default_val: f64,
    pub max_change: Option<f64>,
    pub increment_only: bool,
    pub permission: u32,
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AchievementProgressDef {
    pub stat_name: String,
    pub min_val: f64,
    pub max_val: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AchievementDefinition {
    pub stat_id: u32,
    pub bit: u32,
    pub api_name: String,
    pub display_name: String,
    pub description: String,
    pub icon: String,
    pub icon_gray: String,
    pub hidden: bool,
    pub permission: u32,
    pub protected: bool,
    pub progress: Option<AchievementProgressDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct GameStatsSchema {
    pub app_id: u32,
    pub achievements: Vec<AchievementDefinition>,
    pub stats: Vec<StatDefinition>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct UserStatsState {
    pub achievements: HashMap<String, (bool, u32)>,
    pub stats: HashMap<String, f64>,
}

fn read_bkv_cstr(bytes: &[u8], pos: &mut usize) -> Result<String, String> {
    let start = *pos;
    while *pos < bytes.len() && bytes[*pos] != 0 {
        *pos += 1;
    }
    if *pos >= bytes.len() {
        return Err(format!("Unexpected EOF reading BKV string at offset {}", start));
    }
    let s = String::from_utf8_lossy(&bytes[start..*pos]).into_owned();
    *pos += 1;
    Ok(s)
}

fn read_bkv_node(bytes: &[u8], pos: &mut usize) -> Result<Option<KvNode>, String> {
    if *pos >= bytes.len() {
        return Ok(None);
    }
    let tag = bytes[*pos];
    *pos += 1;
    if tag == 0x08 {
        return Ok(None);
    }
    let name = read_bkv_cstr(bytes, pos)?;
    let value = match tag {
        0x00 => {
            let mut children = Vec::new();
            loop {
                if *pos >= bytes.len() {
                    return Err(format!(
                        "Unexpected EOF inside BKV object '{}' at offset {}",
                        name, *pos
                    ));
                }
                if bytes[*pos] == 0x08 {
                    *pos += 1;
                    break;
                }
                match read_bkv_node(bytes, pos)? {
                    Some(child) => children.push(child),
                    None => break,
                }
            }
            KvValue::Object(children)
        }
        0x01 => KvValue::Str(read_bkv_cstr(bytes, pos)?),
        0x02 => {
            if *pos + 4 > bytes.len() {
                return Err(format!("Unexpected EOF reading BKV Int32 '{}'", name));
            }
            let v = i32::from_le_bytes(bytes[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            KvValue::Int32(v)
        }
        0x03 => {
            if *pos + 4 > bytes.len() {
                return Err(format!("Unexpected EOF reading BKV Float32 '{}'", name));
            }
            let v = f32::from_le_bytes(bytes[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            KvValue::Float32(v)
        }
        0x04 => {
            if *pos + 4 > bytes.len() {
                return Err(format!("Unexpected EOF reading BKV Pointer '{}'", name));
            }
            let v = u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            KvValue::Pointer(v)
        }
        0x05 => {
            let mut units = Vec::new();
            loop {
                if *pos + 2 > bytes.len() {
                    return Err(format!("Unexpected EOF reading BKV WString '{}'", name));
                }
                let unit = u16::from_le_bytes([bytes[*pos], bytes[*pos + 1]]);
                *pos += 2;
                if unit == 0 {
                    break;
                }
                units.push(unit);
            }
            KvValue::WString(units)
        }
        0x06 => {
            if *pos + 4 > bytes.len() {
                return Err(format!("Unexpected EOF reading BKV Color '{}'", name));
            }
            let v = u32::from_le_bytes(bytes[*pos..*pos + 4].try_into().unwrap());
            *pos += 4;
            KvValue::Color(v)
        }
        0x07 => {
            if *pos + 8 > bytes.len() {
                return Err(format!("Unexpected EOF reading BKV UInt64 '{}'", name));
            }
            let v = u64::from_le_bytes(bytes[*pos..*pos + 8].try_into().unwrap());
            *pos += 8;
            KvValue::UInt64(v)
        }
        other => {
            return Err(format!(
                "Unsupported BKV tag 0x{:02X} at offset {}",
                other,
                *pos - 1
            ));
        }
    };
    Ok(Some(KvNode { name, value }))
}

/// Parses a Valve Binary KeyValues (KV1 / BKV) byte buffer into a lossless AST.
pub fn parse_kv1_tree(bytes: &[u8]) -> Result<Vec<KvNode>, String> {
    let mut nodes = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == 0x08 {
            break;
        }
        match read_bkv_node(bytes, &mut pos)? {
            Some(node) => nodes.push(node),
            None => break,
        }
    }
    Ok(nodes)
}

fn serialize_kv1_node(node: &KvNode, out: &mut Vec<u8>) {
    match &node.value {
        KvValue::Object(children) => {
            out.push(0x00);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            for child in children {
                serialize_kv1_node(child, out);
            }
            out.push(0x08);
        }
        KvValue::Str(s) => {
            out.push(0x01);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            out.extend_from_slice(s.as_bytes());
            out.push(0x00);
        }
        KvValue::Int32(v) => {
            out.push(0x02);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            out.extend_from_slice(&v.to_le_bytes());
        }
        KvValue::Float32(v) => {
            out.push(0x03);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            out.extend_from_slice(&v.to_le_bytes());
        }
        KvValue::Pointer(v) => {
            out.push(0x04);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            out.extend_from_slice(&v.to_le_bytes());
        }
        KvValue::WString(units) => {
            out.push(0x05);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            for u in units {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out.extend_from_slice(&0u16.to_le_bytes());
        }
        KvValue::Color(v) => {
            out.push(0x06);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            out.extend_from_slice(&v.to_le_bytes());
        }
        KvValue::UInt64(v) => {
            out.push(0x07);
            out.extend_from_slice(node.name.as_bytes());
            out.push(0x00);
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
}

/// Serializes a BKV AST back to Valve Binary KeyValues format (with root terminator 0x08).
pub fn serialize_kv1_tree(nodes: &[KvNode]) -> Vec<u8> {
    let mut out = Vec::new();
    for node in nodes {
        serialize_kv1_node(node, &mut out);
    }
    out.push(0x08);
    out
}

fn find_child<'a>(nodes: &'a [KvNode], key: &str) -> Option<&'a KvNode> {
    nodes.iter().find(|n| n.name.eq_ignore_ascii_case(key))
}

fn kv_as_str(val: &KvValue) -> Option<String> {
    match val {
        KvValue::Str(s) => Some(s.clone()),
        KvValue::WString(u) => Some(String::from_utf16_lossy(u)),
        KvValue::Int32(i) => Some(i.to_string()),
        KvValue::Float32(f) => Some(f.to_string()),
        KvValue::UInt64(u) => Some(u.to_string()),
        _ => None,
    }
}

fn kv_as_u32(val: &KvValue) -> Option<u32> {
    match val {
        KvValue::Int32(i) => Some(*i as u32),
        KvValue::UInt64(u) => Some(*u as u32),
        KvValue::Pointer(p) => Some(*p),
        KvValue::Color(c) => Some(*c),
        KvValue::Str(s) => s.trim().parse::<i64>().ok().map(|v| v as u32),
        KvValue::Float32(f) => Some(*f as u32),
        _ => None,
    }
}

fn kv_as_f64(val: &KvValue) -> Option<f64> {
    match val {
        KvValue::Float32(f) => Some(*f as f64),
        KvValue::Int32(i) => Some(*i as f64),
        KvValue::UInt64(u) => Some(*u as f64),
        KvValue::Str(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn kv_as_bool(val: &KvValue) -> Option<bool> {
    match val {
        KvValue::Int32(i) => Some(*i != 0),
        KvValue::UInt64(u) => Some(*u != 0),
        KvValue::Str(s) => {
            let clean = s.trim().to_ascii_lowercase();
            match clean.as_str() {
                "1" | "true" | "yes" => Some(true),
                "0" | "false" | "no" | "" => Some(false),
                _ => clean.parse::<i64>().ok().map(|n| n != 0),
            }
        }
        _ => None,
    }
}

fn get_child_str(nodes: &[KvNode], key: &str) -> Option<String> {
    find_child(nodes, key).and_then(|n| kv_as_str(&n.value))
}

fn get_child_u32(nodes: &[KvNode], key: &str) -> Option<u32> {
    find_child(nodes, key).and_then(|n| kv_as_u32(&n.value))
}

fn get_child_f64(nodes: &[KvNode], key: &str) -> Option<f64> {
    find_child(nodes, key).and_then(|n| kv_as_f64(&n.value))
}

fn get_child_bool(nodes: &[KvNode], key: &str) -> Option<bool> {
    find_child(nodes, key).and_then(|n| kv_as_bool(&n.value))
}

fn get_localized_str(node: &KvNode, lang: &str) -> Option<String> {
    match &node.value {
        KvValue::Str(s) if !s.trim().is_empty() => Some(s.clone()),
        KvValue::WString(u) => {
            let s = String::from_utf16_lossy(u);
            if !s.trim().is_empty() { Some(s) } else { None }
        }
        KvValue::Object(children) => {
            let mut candidates: Vec<&str> = Vec::new();
            if !lang.trim().is_empty() {
                candidates.push(lang);
                if lang.eq_ignore_ascii_case("brazilian") {
                    candidates.push("portuguese");
                } else if lang.eq_ignore_ascii_case("portuguese") {
                    candidates.push("brazilian");
                }
            }
            candidates.push("english");

            for cand in candidates {
                if let Some(child) = find_child(children, cand) {
                    if let Some(s) = kv_as_str(&child.value) {
                        if !s.trim().is_empty() {
                            return Some(s);
                        }
                    }
                }
            }
            children.iter().find_map(|c| {
                kv_as_str(&c.value).filter(|s| !s.trim().is_empty())
            })
        }
        _ => None,
    }
}

enum ParsedStatKind {
    Achievements,
    Stat(StatValueType),
}

fn detect_stat_kind(stat_children: &[KvNode]) -> Option<ParsedStatKind> {
    let has_bits = stat_children
        .iter()
        .any(|c| c.name.eq_ignore_ascii_case("bits") && matches!(c.value, KvValue::Object(_)));

    if let Some(type_node) = find_child(stat_children, "type") {
        match &type_node.value {
            KvValue::Int32(code) => match *code {
                1 => return Some(ParsedStatKind::Stat(StatValueType::Integer)),
                2 => return Some(ParsedStatKind::Stat(StatValueType::Float)),
                3 => return Some(ParsedStatKind::Stat(StatValueType::AverageRate)),
                4 | 5 => return Some(ParsedStatKind::Achievements),
                _ => {}
            },
            KvValue::Str(s) => match s.trim().to_ascii_uppercase().as_str() {
                "INT" | "INTEGER" | "1" => {
                    return Some(ParsedStatKind::Stat(StatValueType::Integer))
                }
                "FLOAT" | "2" => return Some(ParsedStatKind::Stat(StatValueType::Float)),
                "AVGRATE" | "AVERAGE_RATE" | "3" => {
                    return Some(ParsedStatKind::Stat(StatValueType::AverageRate))
                }
                "ACHIEVEMENTS" | "GROUPACHIEVEMENTS" | "4" | "5" => {
                    return Some(ParsedStatKind::Achievements)
                }
                _ => {}
            },
            _ => {}
        }
    }

    if has_bits {
        Some(ParsedStatKind::Achievements)
    } else {
        None
    }
}

fn parse_achievement_progress(bit_children: &[KvNode]) -> Option<AchievementProgressDef> {
    let prog_node = find_child(bit_children, "progress")?;
    let KvValue::Object(prog_children) = &prog_node.value else {
        return None;
    };
    let min_val = get_child_f64(prog_children, "min_val").unwrap_or(0.0);
    let max_val = get_child_f64(prog_children, "max_val").unwrap_or(0.0);
    let value_node = find_child(prog_children, "value")?;
    let KvValue::Object(val_children) = &value_node.value else {
        return None;
    };
    let op = get_child_str(val_children, "operation")?;
    if !op.trim().eq_ignore_ascii_case("statvalue") {
        return None;
    }
    let operand1 = get_child_str(val_children, "operand1")?;
    let stat_name = operand1.trim().to_string();
    if stat_name.is_empty() {
        return None;
    }
    Some(AchievementProgressDef {
        stat_name,
        min_val,
        max_val,
    })
}

/// Parses a `UserGameStatsSchema_<app_id>.bin` file into a unified `GameStatsSchema`
/// containing both achievements (with localization, hidden, permission/protected, and progress)
/// and game stats (`Integer`, `Float`, `AverageRate` with bounds and permission metadata).
pub fn parse_user_game_stats_schema(bytes: &[u8], lang: &str) -> Result<GameStatsSchema, String> {
    let roots = parse_kv1_tree(bytes)?;
    if roots.is_empty() {
        return Err("Empty BKV schema".to_string());
    }

    let mut schema = GameStatsSchema::default();
    let mut stats_children_opt: Option<&[KvNode]> = None;

    for root in &roots {
        if root.name.eq_ignore_ascii_case("stats") {
            if let KvValue::Object(ref children) = root.value {
                stats_children_opt = Some(children.as_slice());
                break;
            }
        } else if let KvValue::Object(ref children) = root.value {
            if let Ok(parsed_app_id) = root.name.trim().parse::<u32>() {
                schema.app_id = parsed_app_id;
            }
            if let Some(stats_node) = find_child(children, "stats") {
                if let KvValue::Object(ref sc) = stats_node.value {
                    stats_children_opt = Some(sc.as_slice());
                    break;
                }
            }
        }
    }

    let Some(stats_nodes) = stats_children_opt else {
        return Err("Schema missing 'stats' section".to_string());
    };

    for stat_node in stats_nodes {
        let KvValue::Object(ref stat_children) = stat_node.value else {
            continue;
        };
        let stat_id = stat_node
            .name
            .trim()
            .parse::<u32>()
            .or_else(|_| get_child_u32(stat_children, "id").ok_or(()))
            .unwrap_or(0);

        let Some(kind) = detect_stat_kind(stat_children) else {
            continue;
        };

        let parent_permission = get_child_u32(stat_children, "permission").unwrap_or(0);

        match kind {
            ParsedStatKind::Achievements => {
                for bits_node in stat_children
                    .iter()
                    .filter(|c| c.name.eq_ignore_ascii_case("bits"))
                {
                    let KvValue::Object(ref bits_children) = bits_node.value else {
                        continue;
                    };
                    for bit_node in bits_children {
                        let KvValue::Object(ref bit_children) = bit_node.value else {
                            continue;
                        };
                        let bit = bit_node
                            .name
                            .trim()
                            .parse::<u32>()
                            .or_else(|_| get_child_u32(bit_children, "bit").ok_or(()))
                            .unwrap_or(0);

                        let Some(api_name) = get_child_str(bit_children, "name")
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };

                        let permission = get_child_u32(bit_children, "permission")
                            .unwrap_or(parent_permission);
                        let protected = permission != 0;

                        let mut display_name = String::new();
                        let mut description = String::new();
                        let mut hidden = get_child_bool(bit_children, "hidden").unwrap_or(false);
                        let mut icon = get_child_str(bit_children, "icon").unwrap_or_default();
                        let mut icon_gray = get_child_str(bit_children, "icon_gray")
                            .or_else(|| get_child_str(bit_children, "icongray"))
                            .unwrap_or_default();

                        if let Some(disp_node) = find_child(bit_children, "display") {
                            if let KvValue::Object(ref dc) = disp_node.value {
                                if let Some(n) = find_child(dc, "name")
                                    .and_then(|v| get_localized_str(v, lang))
                                {
                                    display_name = n;
                                }
                                if let Some(d) = find_child(dc, "desc")
                                    .and_then(|v| get_localized_str(v, lang))
                                {
                                    description = d;
                                }
                                if let Some(h) = get_child_bool(dc, "hidden") {
                                    hidden = h;
                                }
                                if let Some(ic) = find_child(dc, "icon")
                                    .and_then(|v| get_localized_str(v, lang))
                                {
                                    icon = ic;
                                }
                                if let Some(ig) = find_child(dc, "icon_gray")
                                    .or_else(|| find_child(dc, "icongray"))
                                    .and_then(|v| get_localized_str(v, lang))
                                {
                                    icon_gray = ig;
                                }
                            }
                        }

                        if display_name.trim().is_empty() {
                            display_name = api_name.clone();
                        }
                        if icon_gray.trim().is_empty() {
                            icon_gray = icon.clone();
                        }

                        let progress = parse_achievement_progress(bit_children);

                        schema.achievements.push(AchievementDefinition {
                            stat_id,
                            bit,
                            api_name,
                            display_name,
                            description,
                            icon,
                            icon_gray,
                            hidden,
                            permission,
                            protected,
                            progress,
                        });
                    }
                }
            }
            ParsedStatKind::Stat(stat_type) => {
                let api_name = get_child_str(stat_children, "name")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| stat_id.to_string());

                let mut display_name = find_child(stat_children, "display")
                    .and_then(|d| match &d.value {
                        KvValue::Object(dc) => {
                            find_child(dc, "name").and_then(|n| get_localized_str(n, lang))
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                if display_name.trim().is_empty() {
                    display_name = api_name.clone();
                }

                let min_val = get_child_f64(stat_children, "min")
                    .or_else(|| get_child_f64(stat_children, "min_val"));
                let max_val = get_child_f64(stat_children, "max")
                    .or_else(|| get_child_f64(stat_children, "max_val"));
                let default_val = get_child_f64(stat_children, "default")
                    .or_else(|| get_child_f64(stat_children, "default_val"))
                    .unwrap_or(0.0);
                let max_change = get_child_f64(stat_children, "maxchange")
                    .or_else(|| get_child_f64(stat_children, "max_change"));
                let increment_only = get_child_bool(stat_children, "incrementonly")
                    .or_else(|| get_child_bool(stat_children, "increment_only"))
                    .unwrap_or(false);

                schema.stats.push(StatDefinition {
                    stat_id,
                    api_name,
                    display_name,
                    stat_type,
                    min_val,
                    max_val,
                    default_val,
                    max_change,
                    increment_only,
                    permission: parent_permission,
                    protected: parent_permission != 0,
                });
            }
        }
    }

    Ok(schema)
}

/// Reads a `UserGameStats_<account_id>_<app_id>.bin` file against a parsed `GameStatsSchema`.
pub fn read_user_game_stats_bin(
    bytes: &[u8],
    schema: &GameStatsSchema,
) -> Result<UserStatsState, String> {
    let roots = parse_kv1_tree(bytes)?;
    let mut state = UserStatsState::default();

    let cache_children = roots.iter().find_map(|r| {
        if r.name.eq_ignore_ascii_case("cache") {
            if let KvValue::Object(ref c) = r.value {
                return Some(c.as_slice());
            }
        }
        None
    });

    let mut stat_data_map: HashMap<u32, (Option<&KvValue>, HashMap<u32, u32>)> = HashMap::new();
    if let Some(children) = cache_children {
        for sec in children {
            let Ok(stat_id) = sec.name.trim().parse::<u32>() else {
                continue;
            };
            let KvValue::Object(ref sec_children) = sec.value else {
                continue;
            };
            let raw_data = find_child(sec_children, "data").map(|n| &n.value);
            let mut times = HashMap::new();
            if let Some(times_node) = find_child(sec_children, "AchievementTimes") {
                if let KvValue::Object(ref t_children) = times_node.value {
                    for tn in t_children {
                        if let (Ok(bit), Some(ts)) =
                            (tn.name.trim().parse::<u32>(), kv_as_u32(&tn.value))
                        {
                            times.insert(bit, ts);
                        }
                    }
                }
            }
            stat_data_map.insert(stat_id, (raw_data, times));
        }
    }

    for ach in &schema.achievements {
        if ach.bit >= 32 {
            state.achievements.insert(ach.api_name.clone(), (false, 0));
            continue;
        }
        if let Some((Some(data_val), times)) = stat_data_map.get(&ach.stat_id) {
            if let Some(bits) = kv_as_u32(data_val) {
                let unlocked = (bits & (1u32 << ach.bit)) != 0;
                let unlock_time = if unlocked {
                    times.get(&ach.bit).copied().unwrap_or(0)
                } else {
                    0
                };
                state
                    .achievements
                    .insert(ach.api_name.clone(), (unlocked, unlock_time));
            } else {
                state.achievements.insert(ach.api_name.clone(), (false, 0));
            }
        } else {
            state.achievements.insert(ach.api_name.clone(), (false, 0));
        }
    }

    for st in &schema.stats {
        let val = if let Some((Some(data_val), _)) = stat_data_map.get(&st.stat_id) {
            match st.stat_type {
                StatValueType::Integer => kv_as_u32(data_val)
                    .map(|u| (u as i32) as f64)
                    .unwrap_or(st.default_val),
                StatValueType::Float | StatValueType::AverageRate => match data_val {
                    KvValue::Float32(f) => *f as f64,
                    other => kv_as_u32(other)
                        .map(|u| f32::from_bits(u) as f64)
                        .unwrap_or(st.default_val),
                },
            }
        } else {
            st.default_val
        };
        state.stats.insert(st.api_name.clone(), val);
    }

    Ok(state)
}

fn find_or_create_object_child<'a>(children: &'a mut Vec<KvNode>, name: &str) -> &'a mut Vec<KvNode> {
    if let Some(pos) = children.iter().position(|n| {
        n.name.eq_ignore_ascii_case(name) && matches!(n.value, KvValue::Object(_))
    }) {
        match &mut children[pos].value {
            KvValue::Object(ref mut v) => return v,
            _ => unreachable!(),
        }
    }
    children.push(KvNode {
        name: name.to_string(),
        value: KvValue::Object(Vec::new()),
    });
    match &mut children.last_mut().unwrap().value {
        KvValue::Object(ref mut v) => v,
        _ => unreachable!(),
    }
}

fn set_or_insert_int32(children: &mut Vec<KvNode>, name: &str, value: i32) {
    if let Some(node) = children.iter_mut().find(|n| n.name.eq_ignore_ascii_case(name)) {
        node.value = KvValue::Int32(value);
    } else {
        children.push(KvNode {
            name: name.to_string(),
            value: KvValue::Int32(value),
        });
    }
}

/// Applies achievement and stat changes directly to a `UserGameStats_<account>_<app>.bin` BKV
/// payload while preserving all untouched sections, stats, `crc`, `PendingChanges`, `state`, and `pendingbits`.
pub fn apply_changes_to_user_game_stats_bin(
    existing_bytes: Option<&[u8]>,
    schema: &GameStatsSchema,
    ach_changes: &HashMap<String, bool>,
    stat_changes: &HashMap<String, f64>,
    now_ts: u32,
) -> Result<Vec<u8>, String> {
    let mut roots = match existing_bytes {
        Some(bytes) if !bytes.is_empty() => parse_kv1_tree(bytes)?,
        _ => vec![KvNode {
            name: "cache".to_string(),
            value: KvValue::Object(vec![
                KvNode {
                    name: "crc".to_string(),
                    value: KvValue::Int32(0),
                },
                KvNode {
                    name: "PendingChanges".to_string(),
                    value: KvValue::Int32(0),
                },
            ]),
        }],
    };

    let cache_children = find_or_create_object_child(&mut roots, "cache");

    // Apply achievement bit toggles + AchievementTimes updates
    let ach_lookup: HashMap<&str, &AchievementDefinition> = schema
        .achievements
        .iter()
        .map(|a| (a.api_name.as_str(), a))
        .collect();

    let mut sorted_ach_changes: Vec<(&String, &bool)> = ach_changes.iter().collect();
    sorted_ach_changes.sort_by(|a, b| a.0.cmp(b.0));

    for (api_name, &desired_unlocked) in sorted_ach_changes {
        let Some(def) = ach_lookup.get(api_name.as_str()) else {
            continue;
        };
        if def.bit >= 32 {
            continue;
        }
        let stat_key = def.stat_id.to_string();
        let stat_sec = find_or_create_object_child(cache_children, &stat_key);

        let cur_bits = get_child_u32(stat_sec, "data").unwrap_or(0);
        let mask = 1u32 << def.bit;
        let new_bits = if desired_unlocked {
            cur_bits | mask
        } else {
            cur_bits & !mask
        };
        set_or_insert_int32(stat_sec, "data", new_bits as i32);

        // Keep pendingbits consistent if it already exists in this section
        if let Some(pb_node) = stat_sec
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case("pendingbits"))
        {
            let cur_pb = kv_as_u32(&pb_node.value).unwrap_or(0);
            let new_pb = if desired_unlocked {
                cur_pb | mask
            } else {
                cur_pb & !mask
            };
            pb_node.value = KvValue::Int32(new_pb as i32);
        }

        let bit_key = def.bit.to_string();
        if desired_unlocked {
            let times_sec = find_or_create_object_child(stat_sec, "AchievementTimes");
            let existing_ts = get_child_u32(times_sec, &bit_key).unwrap_or(0);
            if existing_ts == 0 || (cur_bits & mask) == 0 {
                set_or_insert_int32(times_sec, &bit_key, now_ts as i32);
            }
        } else if let Some(times_node) = stat_sec
            .iter_mut()
            .find(|n| n.name.eq_ignore_ascii_case("AchievementTimes"))
        {
            if let KvValue::Object(ref mut times_sec) = times_node.value {
                times_sec.retain(|n| !n.name.eq_ignore_ascii_case(&bit_key));
            }
        }
    }

    // Apply stat value updates (Int32 or Float32 bit-encoded in `data`)
    let stat_lookup: HashMap<&str, &StatDefinition> = schema
        .stats
        .iter()
        .map(|s| (s.api_name.as_str(), s))
        .collect();

    let mut sorted_stat_changes: Vec<(&String, &f64)> = stat_changes.iter().collect();
    sorted_stat_changes.sort_by(|a, b| a.0.cmp(b.0));

    for (api_name, &new_val) in sorted_stat_changes {
        let Some(def) = stat_lookup.get(api_name.as_str()) else {
            continue;
        };
        let stat_key = def.stat_id.to_string();
        let stat_sec = find_or_create_object_child(cache_children, &stat_key);

        let encoded: i32 = match def.stat_type {
            StatValueType::Integer => new_val.round() as i32,
            StatValueType::Float | StatValueType::AverageRate => {
                (new_val as f32).to_bits() as i32
            }
        };
        set_or_insert_int32(stat_sec, "data", encoded);
    }

    Ok(serialize_kv1_tree(&roots))
}

/// Resets all stats defined in `schema` back to their `default_val` inside a lossless BKV AST
/// for `UserGameStats_<accountId>_<appId>.bin`. When `achievements_too` is `true`, also clears
/// all schema achievement bits (`data` and `pendingbits` when present) and removes their
/// entries from `AchievementTimes`. All unrelated sections/keys (e.g. `crc`, `PendingChanges`)
/// are preserved.
pub fn apply_reset_all_stats_to_user_game_stats_bin(
    existing_bytes: Option<&[u8]>,
    schema: &GameStatsSchema,
    achievements_too: bool,
) -> Result<Vec<u8>, String> {
    let mut roots = match existing_bytes {
        Some(bytes) if !bytes.is_empty() => parse_kv1_tree(bytes)?,
        _ => vec![KvNode {
            name: "cache".to_string(),
            value: KvValue::Object(vec![
                KvNode {
                    name: "crc".to_string(),
                    value: KvValue::Int32(0),
                },
                KvNode {
                    name: "PendingChanges".to_string(),
                    value: KvValue::Int32(0),
                },
            ]),
        }],
    };

    let cache_children = find_or_create_object_child(&mut roots, "cache");

    // 1. Reset all stats to schema default_val
    for st in &schema.stats {
        let stat_key = st.stat_id.to_string();
        let stat_sec = find_or_create_object_child(cache_children, &stat_key);
        let encoded: i32 = match st.stat_type {
            StatValueType::Integer => st.default_val.round() as i32,
            StatValueType::Float | StatValueType::AverageRate => {
                (st.default_val as f32).to_bits() as i32
            }
        };
        set_or_insert_int32(stat_sec, "data", encoded);
    }

    // 2. Optionally clear all achievement bits, pendingbits, and AchievementTimes
    if achievements_too {
        for ach in &schema.achievements {
            if ach.bit >= 32 {
                continue;
            }
            let stat_key = ach.stat_id.to_string();
            let stat_sec = find_or_create_object_child(cache_children, &stat_key);
            let mask = 1u32 << ach.bit;

            let cur_bits = get_child_u32(stat_sec, "data").unwrap_or(0);
            set_or_insert_int32(stat_sec, "data", (cur_bits & !mask) as i32);

            if let Some(pb_node) = stat_sec
                .iter_mut()
                .find(|n| n.name.eq_ignore_ascii_case("pendingbits"))
            {
                let cur_pb = kv_as_u32(&pb_node.value).unwrap_or(0);
                pb_node.value = KvValue::Int32((cur_pb & !mask) as i32);
            }

            let bit_key = ach.bit.to_string();
            if let Some(times_node) = stat_sec
                .iter_mut()
                .find(|n| n.name.eq_ignore_ascii_case("AchievementTimes"))
            {
                if let KvValue::Object(ref mut times_sec) = times_node.value {
                    times_sec.retain(|n| !n.name.eq_ignore_ascii_case(&bit_key));
                }
            }
        }
    }

    Ok(serialize_kv1_tree(&roots))
}

/// Atomically writes `data` to `path` after backing up any existing file to `<path>.bak`.
pub fn write_file_atomic_with_backup(path: &Path, data: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create parent directory: {}", e))?;
        }
    }

    let mut bak_os: OsString = path.as_os_str().to_os_string();
    bak_os.push(".bak");
    let bak_path = PathBuf::from(bak_os);

    let mut tmp_os: OsString = path.as_os_str().to_os_string();
    tmp_os.push(".ck_tmp");
    let tmp_path = PathBuf::from(tmp_os);

    let had_existing = path.exists();
    if had_existing {
        fs::copy(path, &bak_path)
            .map_err(|e| format!("Failed to create backup '{}': {}", bak_path.display(), e))?;
    }

    {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|e| format!("Failed to create temp file '{}': {}", tmp_path.display(), e))?;
        if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Failed to write temp file: {}", e));
        }
    }

    if let Err(_rename_err) = fs::rename(&tmp_path, path) {
        // On Windows, fs::rename fails when destination exists; remove destination and retry
        if path.exists() {
            if let Err(rem_err) = fs::remove_file(path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!("Failed to replace target file: {}", rem_err));
            }
        }
        if let Err(retry_err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            if had_existing && bak_path.exists() {
                let _ = fs::copy(&bak_path, path);
            }
            return Err(format!("Failed to commit atomic rename: {}", retry_err));
        }
    }

    Ok(())
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((input.len() + 2) / 3 * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = if chunk.len() > 1 { chunk[1] as usize } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as usize } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) & 0x3F] as char);
        out.push(TABLE[(triple >> 12) & 0x3F] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(triple >> 6) & 0x3F] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[triple & 0x3F] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Valve Binary KeyValues (BKV / KV1) Writer
pub struct BkvWriter {
    buf: Vec<u8>,
}

impl BkvWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn begin_section(&mut self, name: &str) {
        self.buf.push(0x00);
        self.buf.extend_from_slice(name.as_bytes());
        self.buf.push(0x00);
    }

    pub fn end_section(&mut self) {
        self.buf.push(0x08);
    }

    pub fn write_int(&mut self, name: &str, val: u32) {
        self.buf.push(0x02);
        self.buf.extend_from_slice(name.as_bytes());
        self.buf.push(0x00);
        self.buf.extend_from_slice(&val.to_le_bytes());
    }

    pub fn write_str(&mut self, name: &str, val: &str) {
        self.buf.push(0x01);
        self.buf.extend_from_slice(name.as_bytes());
        self.buf.push(0x00);
        self.buf.extend_from_slice(val.as_bytes());
        self.buf.push(0x00);
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Generates a binary `UserGameStats_<account>_<app>.bin` formatted for Steam's native engine.
pub fn export_user_game_stats_bin(stats: &GameStatsData) -> Vec<u8> {
    let mut bkv = BkvWriter::new();
    bkv.begin_section("cache");
    bkv.write_int("crc", 0);
    bkv.write_int("PendingChanges", 0);

    let mut stat_ach_map: HashMap<u32, Vec<&AchievementUnlockRecord>> = HashMap::new();
    for a in &stats.achievements {
        let sid = if a.stat_id != 0 { a.stat_id } else { 1 };
        stat_ach_map.entry(sid).or_default().push(a);
    }

    let mut emitted_stats = HashSet::new();
    for s in &stats.stats {
        emitted_stats.insert(s.stat_id);
        let stat_name = s.stat_id.to_string();
        bkv.begin_section(&stat_name);
        bkv.write_int("data", s.value);

        if let Some(achs) = stat_ach_map.get(&s.stat_id) {
            bkv.begin_section("AchievementTimes");
            for a in achs {
                if a.unlocked && a.unlock_time > 0 {
                    let bit_name = a.bit.to_string();
                    bkv.write_int(&bit_name, a.unlock_time as u32);
                }
            }
            bkv.end_section();
        }
        bkv.end_section();
    }

    for (&stat_id, achs) in &stat_ach_map {
        if emitted_stats.contains(&stat_id) {
            continue;
        }
        let stat_name = stat_id.to_string();
        bkv.begin_section(&stat_name);
        let mut bits = 0u32;
        for a in achs {
            if a.unlocked && a.bit < 32 {
                bits |= 1 << a.bit;
            }
        }
        bkv.write_int("data", bits);
        bkv.begin_section("AchievementTimes");
        for a in achs {
            if a.unlocked && a.unlock_time > 0 {
                let bit_name = a.bit.to_string();
                bkv.write_int(&bit_name, a.unlock_time as u32);
            }
        }
        bkv.end_section();
        bkv.end_section();
    }

    bkv.end_section(); // cache
    bkv.end_section(); // root terminator (0x08)
    bkv.into_bytes()
}

/// Updates or creates the AppID playtime entry inside Steam's `localconfig.vdf`.
pub fn update_localconfig_playtime(
    content: &str,
    app_id: u32,
    playtime_minutes: u64,
    last_played_ts: u64,
) -> String {
    let app_str = app_id.to_string();

    // Look for existing app block: "<app_id>"
    if let Some(app_idx) = find_vdf_key_case_insensitive(content, &app_str) {
        // App exists, update its keys inside its block
        if let Some(open_brace) = content[app_idx..].find('{') {
            let block_start = app_idx + open_brace;
            if let Some(block_len) = find_matching_brace(&content[block_start..]) {
                let block_end = block_start + block_len;
                let app_block = &content[block_start + 1..block_end - 1];

                let mut updated_block = app_block.to_string();

                // 1. Playtime
                updated_block = update_or_append_vdf_prop(&updated_block, "Playtime", &playtime_minutes.to_string());
                // 2. PlaytimeWindows
                updated_block = update_or_append_vdf_prop(&updated_block, "PlaytimeWindows", &playtime_minutes.to_string());
                // 3. LastPlayed
                if last_played_ts > 0 {
                    updated_block = update_or_append_vdf_prop(&updated_block, "LastPlayed", &last_played_ts.to_string());
                }

                let mut result = String::with_capacity(content.len() + 128);
                result.push_str(&content[..block_start + 1]);
                result.push_str(&updated_block);
                result.push_str(&content[block_end - 1..]);
                return result;
            }
        }
    }

    // If app doesn't exist, insert into apps / Apps section
    let apps_key = if let Some(idx) = find_vdf_key_case_insensitive(content, "apps") {
        Some((idx, "apps"))
    } else if let Some(idx) = find_vdf_key_case_insensitive(content, "Apps") {
        Some((idx, "Apps"))
    } else {
        None
    };

    if let Some((apps_idx, _)) = apps_key {
        if let Some(open_brace) = content[apps_idx..].find('{') {
            let insert_pos = apps_idx + open_brace + 1;
            let mut result = String::with_capacity(content.len() + 256);
            result.push_str(&content[..insert_pos]);
            result.push_str(&format!(
                "\n\t\t\t\t\t\"{}\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"Playtime\"\t\t\"{}\"\n\t\t\t\t\t\t\"PlaytimeWindows\"\t\t\"{}\"\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"{}\"\n\t\t\t\t\t}}",
                app_id, playtime_minutes, playtime_minutes, last_played_ts
            ));
            result.push_str(&content[insert_pos..]);
            return result;
        }
    }

    // Fallback: create complete default structure if file was minimal or empty
    format!(
        "\"UserLocalConfigStore\"\n{{\n\t\"Software\"\n\t{{\n\t\t\"Valve\"\n\t\t{{\n\t\t\t\"Steam\"\n\t\t\t{{\n\t\t\t\t\"apps\"\n\t\t\t\t{{\n\t\t\t\t\t\"{}\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"Playtime\"\t\t\"{}\"\n\t\t\t\t\t\t\"PlaytimeWindows\"\t\t\"{}\"\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"{}\"\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n",
        app_id, playtime_minutes, playtime_minutes, last_played_ts
    )
}

fn update_or_append_vdf_prop(block: &str, prop_name: &str, new_val: &str) -> String {
    if let Some(idx) = find_vdf_key_case_insensitive(block, prop_name) {
        // Find quotes for value after prop_name
        let after_key = &block[idx + prop_name.len() + 2..]; // skip past key quotes
        if let Some(first_quote) = after_key.find('"') {
            let val_start = idx + prop_name.len() + 2 + first_quote + 1;
            if let Some(second_quote) = block[val_start..].find('"') {
                let val_end = val_start + second_quote;
                let old_val_str = &block[val_start..val_end];
                let old_num: u64 = old_val_str.parse().unwrap_or(0);
                let new_num: u64 = new_val.parse().unwrap_or(0);
                let final_val = old_num.max(new_num).to_string();

                let mut out = String::with_capacity(block.len() + 16);
                out.push_str(&block[..val_start]);
                out.push_str(&final_val);
                out.push_str(&block[val_end..]);
                return out;
            }
        }
    }
    // Property missing: append it
    format!("{}\n\t\t\t\t\t\t\"{}\"\t\t\"{}\"", block.trim_end(), prop_name, new_val)
}

fn find_vdf_key_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let lower_h = haystack.to_lowercase();
    let lower_n = format!("\"{}\"", needle.to_lowercase());
    lower_h.find(&lower_n)
}

fn find_matching_brace(s: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in s.char_indices() {
        if c == '{' {
            depth += 1;
        } else if c == '}' {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
    }
    None
}

/// Updates or creates the `Steam/userdata/<account_id>/config/librarycache/<app_id>.json` file.
pub fn update_librarycache_json(
    json_content: &str,
    achievements: &[AchievementUnlockRecord],
) -> Option<String> {
    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(json_content) else {
        return None;
    };

    let Some(arr) = val.as_array_mut() else {
        return None;
    };

    let ach_map: HashMap<&str, &AchievementUnlockRecord> = achievements
        .iter()
        .map(|a| (a.id.as_str(), a))
        .collect();

    let mut updated_any = false;

    for item in arr {
        let Some(sec) = item.as_array_mut() else { continue };
        if sec.len() >= 2 && sec[0].as_str() == Some("achievements") {
            if let Some(data) = sec[1].get_mut("data") {
                let mut unlocked_count = 0usize;

                let lists = ["vecHighlight", "vecAchievedHidden", "vecUnachieved"];
                for list_name in lists {
                    if let Some(list) = data.get_mut(list_name).and_then(|v| v.as_array_mut()) {
                        for entry in list {
                            if let Some(id_str) = entry.get("strID").and_then(|v| v.as_str()) {
                                if let Some(rec) = ach_map.get(id_str) {
                                    if rec.unlocked {
                                        entry["bAchieved"] = serde_json::Value::Bool(true);
                                        if rec.unlock_time > 0 {
                                            entry["rtUnlocked"] =
                                                serde_json::Value::Number(rec.unlock_time.into());
                                        }
                                        updated_any = true;
                                    } else if rec.manual_override {
                                        entry["bAchieved"] = serde_json::Value::Bool(false);
                                        entry["rtUnlocked"] = serde_json::Value::Number(0u64.into());
                                        updated_any = true;
                                    }
                                }
                            }
                            if entry.get("bAchieved").and_then(|v| v.as_bool()) == Some(true) {
                                unlocked_count += 1;
                            }
                        }
                    }
                }
                data["nAchieved"] = serde_json::Value::Number(unlocked_count.into());
            }
        }
    }

    if updated_any {
        serde_json::to_string(&val).ok()
    } else {
        None
    }
}

/// Captures all local game stats (playtime, achievements, schema, raw bins) for an app from Steam.
pub fn capture_local_game_stats(
    steam_path: &Path,
    account_id: u32,
    app_id: u32,
) -> Option<GameStatsData> {
    let mut data = GameStatsData {
        app_id,
        account_id,
        updated_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        ..Default::default()
    };

    // 1. Playtime from localconfig.vdf
    let userdata_acct = steam_path.join("userdata").join(account_id.to_string());
    let lc_path = userdata_acct.join("config").join("localconfig.vdf");
    if let Ok(content) = fs::read_to_string(&lc_path) {
        let playtime_map = crate::config::parse_localconfig_playtime(&content);
        if let Some(info) = playtime_map.get(&app_id) {
            data.playtime_minutes = info.playtime_minutes;
            data.playtime_windows = info.playtime_minutes;
            data.last_played_ts = info.last_played_ts;
        }
    }

    // 2. Achievements from UserGameStats_<account_id>_<app_id>.bin
    let stats_bin_path = steam_path
        .join("appcache")
        .join("stats")
        .join(format!("UserGameStats_{}_{}.bin", account_id, app_id));
    let stats_bin_bytes = fs::read(&stats_bin_path).ok();
    if let Some(ref bytes) = stats_bin_bytes {
        data.raw_user_game_stats_b64 = Some(base64_encode(bytes));
        if let Ok(mtime) = fs::metadata(&stats_bin_path)
            .and_then(|m| m.modified())
            .and_then(|t| {
                t.duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
            })
        {
            data.stats_bin_mtime = mtime.as_secs();
        }
    }

    // 3. Schema from UserGameStatsSchema_<app_id>.bin
    let schema_bin_path = steam_path
        .join("appcache")
        .join("stats")
        .join(format!("UserGameStatsSchema_{}.bin", app_id));
    let schema_bin_bytes = fs::read(&schema_bin_path).ok();
    if let Some(ref bytes) = schema_bin_bytes {
        data.schema_b64 = Some(base64_encode(bytes));
    }

    // 3b. Decode BKV achievements & stats directly when both schema and user bin exist
    let mut ach_by_id: HashMap<String, AchievementUnlockRecord> = HashMap::new();
    if let (Some(schema_bytes), Some(user_bytes)) = (&schema_bin_bytes, &stats_bin_bytes) {
        if let Ok(parsed_schema) = parse_user_game_stats_schema(schema_bytes, "english") {
            if let Ok(user_state) = read_user_game_stats_bin(user_bytes, &parsed_schema) {
                for def in &parsed_schema.achievements {
                    let (unlocked, ts) = user_state
                        .achievements
                        .get(&def.api_name)
                        .copied()
                        .unwrap_or((false, 0));
                    ach_by_id.insert(
                        def.api_name.clone(),
                        AchievementUnlockRecord {
                            id: def.api_name.clone(),
                            stat_id: def.stat_id,
                            bit: def.bit,
                            unlocked,
                            unlock_time: ts as u64,
                            manual_override: false,
                            manual_updated_at: 0,
                        },
                    );
                }
                for st in &parsed_schema.stats {
                    if let Some(&val) = user_state.stats.get(&st.api_name) {
                        let encoded = match st.stat_type {
                            StatValueType::Integer => (val.round() as i32) as u32,
                            StatValueType::Float | StatValueType::AverageRate => {
                                (val as f32).to_bits()
                            }
                        };
                        data.stats.push(StatRecord {
                            stat_id: st.stat_id,
                            value: encoded,
                            is_float: matches!(
                                st.stat_type,
                                StatValueType::Float | StatValueType::AverageRate
                            ),
                            manual_override: false,
                            manual_updated_at: 0,
                        });
                    }
                }
                data.stats.sort_by_key(|s| s.stat_id);
            }
        }
    }

    // 4. Library cache JSON from userdata/<account_id>/config/librarycache/<app_id>.json
    let lc_json_path = userdata_acct.join("config").join("librarycache").join(format!("{}.json", app_id));
    if let Ok(content) = fs::read_to_string(&lc_json_path) {
        data.librarycache_achievements_b64 = Some(base64_encode(content.as_bytes()));

        // Parse achievements from json (enriches or fills when BKV was absent)
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some(sec) = item.as_array() {
                        if sec.len() >= 2 && sec[0].as_str() == Some("achievements") {
                            if let Some(d) = sec[1].get("data") {
                                for list_name in ["vecHighlight", "vecAchievedHidden", "vecUnachieved"] {
                                    if let Some(list) = d.get(list_name).and_then(|v| v.as_array()) {
                                        for entry in list {
                                            if let Some(id) = entry.get("strID").and_then(|v| v.as_str()) {
                                                let unlocked = entry.get("bAchieved").and_then(|v| v.as_bool()).unwrap_or(false);
                                                let ts = entry.get("rtUnlocked").and_then(|v| v.as_u64()).unwrap_or(0);
                                                ach_by_id
                                                    .entry(id.to_string())
                                                    .and_modify(|rec| {
                                                        if rec.unlocked && rec.unlock_time == 0 && ts > 0 {
                                                            rec.unlock_time = ts;
                                                        }
                                                    })
                                                    .or_insert_with(|| AchievementUnlockRecord {
                                                        id: id.to_string(),
                                                        stat_id: 1,
                                                        bit: 0,
                                                        unlocked,
                                                        unlock_time: ts,
                                                        manual_override: false,
                                                        manual_updated_at: 0,
                                                    });
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if !ach_by_id.is_empty() {
        data.achievements = ach_by_id.into_values().collect();
        data.achievements.sort_by(|a, b| a.id.cmp(&b.id));
    }

    if data.playtime_minutes == 0
        && data.last_played_ts == 0
        && data.achievements.is_empty()
        && data.stats.is_empty()
        && data.raw_user_game_stats_b64.is_none()
    {
        return None;
    }

    Some(data)
}

/// Restores game stats (playtime, achievements, native BKV, and library cache) to the local Steam install.
pub fn restore_local_game_stats(
    steam_path: &Path,
    account_id: u32,
    app_id: u32,
    stats: &GameStatsData,
) -> Result<(), String> {
    let userdata_acct = steam_path.join("userdata").join(account_id.to_string());
    let stats_dir = steam_path.join("appcache").join("stats");
    let _ = fs::create_dir_all(&stats_dir);

    // 1. Restore localconfig.vdf (Playtime & LastPlayed)
    if stats.playtime_minutes > 0 || stats.last_played_ts > 0 {
        let lc_path = userdata_acct.join("config").join("localconfig.vdf");
        if let Some(parent) = lc_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let current_content = fs::read_to_string(&lc_path).unwrap_or_default();
        let updated_vdf = update_localconfig_playtime(
            &current_content,
            app_id,
            stats.playtime_minutes,
            stats.last_played_ts,
        );
        let _ = fs::write(&lc_path, updated_vdf);
    }

    // 2. Restore UserGameStatsSchema_<app_id>.bin if available
    let schema_bin_path = stats_dir.join(format!("UserGameStatsSchema_{}.bin", app_id));
    if !schema_bin_path.exists() {
        if let Some(ref b64) = stats.schema_b64 {
            if let Some(bytes) = base64_decode(b64) {
                let _ = fs::write(&schema_bin_path, bytes);
            }
        }
    }

    // 3. Restore UserGameStats_<account_id>_<app_id>.bin
    let user_stats_bin_path = stats_dir.join(format!("UserGameStats_{}_{}.bin", account_id, app_id));
    let bin_bytes = if let Some(ref b64) = stats.raw_user_game_stats_b64 {
        base64_decode(b64)
    } else {
        None
    };

    let final_bytes = bin_bytes.unwrap_or_else(|| export_user_game_stats_bin(stats));
    if !final_bytes.is_empty() {
        let _ = fs::write(&user_stats_bin_path, final_bytes);
    }

    // 4. Restore librarycache/<app_id>.json
    let libcache_dir = userdata_acct.join("config").join("librarycache");
    let _ = fs::create_dir_all(&libcache_dir);
    let libcache_file = libcache_dir.join(format!("{}.json", app_id));

    if libcache_file.exists() {
        if let Ok(content) = fs::read_to_string(&libcache_file) {
            if let Some(updated) = update_librarycache_json(&content, &stats.achievements) {
                let _ = fs::write(&libcache_file, updated);
            }
        }
    } else if let Some(ref b64) = stats.librarycache_achievements_b64 {
        if let Some(bytes) = base64_decode(b64) {
            let _ = fs::write(&libcache_file, bytes);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_base64_roundtrip() {
        let sample = b"ChronoKeep Achievements Sync Test Payload \x00\x01\x02\xFF";
        let encoded = base64_encode(sample);
        let decoded = base64_decode(&encoded).expect("failed decode");
        assert_eq!(sample.as_slice(), decoded.as_slice());
    }

    #[test]
    fn test_monotonic_merge() {
        let mut d1 = GameStatsData {
            app_id: 3010850,
            account_id: 12345,
            playtime_minutes: 50,
            last_played_ts: 1000,
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_1".into(),
                    stat_id: 1,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 500,
                    ..Default::default()
                },
                AchievementUnlockRecord {
                    id: "ACH_2".into(),
                    stat_id: 1,
                    bit: 1,
                    unlocked: false,
                    unlock_time: 0,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let d2 = GameStatsData {
            app_id: 3010850,
            account_id: 12345,
            playtime_minutes: 120,
            last_played_ts: 2000,
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_2".into(),
                    stat_id: 1,
                    bit: 1,
                    unlocked: true,
                    unlock_time: 1500,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        d1.merge_with(&d2);

        assert_eq!(d1.playtime_minutes, 120);
        assert_eq!(d1.last_played_ts, 2000);
        assert_eq!(d1.achievements.len(), 2);
        assert!(d1.achievements.iter().all(|a| a.unlocked));
    }

    #[test]
    fn test_update_localconfig_playtime_insert_and_update() {
        let vdf = r#""UserLocalConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"apps"
				{
					"100"
					{
						"Playtime"		"10"
						"LastPlayed"		"500"
					}
				}
			}
		}
	}
}
"#;
        // 1. Update existing app 100 with higher playtime
        let updated = update_localconfig_playtime(vdf, 100, 45, 1200);
        assert!(updated.contains("\"Playtime\"\t\t\"45\""));
        assert!(updated.contains("\"LastPlayed\"\t\t\"1200\""));

        // 2. Insert new app 200
        let inserted = update_localconfig_playtime(&updated, 200, 90, 1500);
        assert!(inserted.contains("\"200\""));
        assert!(inserted.contains("\"Playtime\"\t\t\"90\""));
    }

    #[test]
    fn test_export_bkv_structure() {
        let stats = GameStatsData {
            app_id: 3010850,
            account_id: 12345,
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_1".into(),
                    stat_id: 1,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 1730000000,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let bin = export_user_game_stats_bin(&stats);
        assert!(!bin.is_empty());
        assert_eq!(bin[0], 0x00); // Section start
        assert_eq!(bin[bin.len() - 1], 0x08); // End
    }

    #[test]
    fn test_stats_json_serialization_and_roundtrip() {
        let stats = GameStatsData {
            app_id: 3010850,
            account_id: 99999,
            playtime_minutes: 185,
            playtime_windows: 185,
            last_played_ts: 1730500000,
            stats: vec![StatRecord {
                stat_id: 1,
                value: 42,
                ..Default::default()
            }],
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_WIN_GAME".into(),
                    stat_id: 1,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 1730500100,
                    ..Default::default()
                },
                AchievementUnlockRecord {
                    id: "ACH_COLLECT_ALL".into(),
                    stat_id: 1,
                    bit: 1,
                    unlocked: false,
                    unlock_time: 0,
                    ..Default::default()
                },
            ],
            schema_b64: Some("U0NIRU1BX1RFU1Q=".into()),
            raw_user_game_stats_b64: Some("QktWX1RFU1Q=".into()),
            librarycache_achievements_b64: None,
            updated_at: 1730500200,
            manual_revision: 0,
            ..Default::default()
        };

        let json_str = serde_json::to_string_pretty(&stats).expect("failed serialize");
        assert!(json_str.contains("\"app_id\": 3010850"));
        assert!(json_str.contains("\"ACH_WIN_GAME\""));

        let restored: GameStatsData = serde_json::from_str(&json_str).expect("failed deserialize");
        assert_eq!(restored.app_id, 3010850);
        assert_eq!(restored.account_id, 99999);
        assert_eq!(restored.playtime_minutes, 185);
        assert_eq!(restored.achievements.len(), 2);
        assert!(restored.achievements[0].unlocked);
        assert!(!restored.achievements[1].unlocked);
        assert_eq!(restored.schema_b64.as_deref(), Some("U0NIRU1BX1RFU1Q="));
    }

    #[test]
    fn test_librarycache_json_update() {
        let mock_json = r#"[
            ["appinfo", {}],
            ["achievements", {
                "data": {
                    "vecHighlight": [
                        { "strID": "ACH_01", "bAchieved": false, "rtUnlocked": 0 }
                    ],
                    "vecAchievedHidden": [],
                    "vecUnachieved": [
                        { "strID": "ACH_02", "bAchieved": false, "rtUnlocked": 0 }
                    ],
                    "nAchieved": 0
                }
            }]
        ]"#;

        let achs = vec![
            AchievementUnlockRecord {
                id: "ACH_01".into(),
                stat_id: 1,
                bit: 0,
                unlocked: true,
                unlock_time: 1730500000,
                ..Default::default()
            },
        ];

        let updated = update_librarycache_json(mock_json, &achs).expect("failed to update librarycache");
        assert!(updated.contains("\"bAchieved\":true"));
        assert!(updated.contains("1730500000"));
        assert!(updated.contains("\"nAchieved\":1"));
    }

    fn kv_obj(name: &str, children: Vec<KvNode>) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Object(children),
        }
    }

    fn kv_str(name: &str, val: &str) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Str(val.to_string()),
        }
    }

    fn kv_int(name: &str, val: i32) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Int32(val),
        }
    }

    fn kv_flt(name: &str, val: f32) -> KvNode {
        KvNode {
            name: name.to_string(),
            value: KvValue::Float32(val),
        }
    }

    fn build_sample_schema_bkv() -> Vec<u8> {
        let tree = vec![kv_obj(
            "232090",
            vec![kv_obj(
                "stats",
                vec![
                    kv_obj(
                        "1",
                        vec![
                            kv_str("type", "INT"),
                            kv_str("name", "STAT_KILLS"),
                            kv_int("min", 0),
                            kv_int("max", 1000),
                            kv_int("default", 0),
                            kv_int("incrementonly", 1),
                            kv_int("permission", 0),
                            kv_obj(
                                "display",
                                vec![kv_obj(
                                    "name",
                                    vec![
                                        kv_str("english", "Total Kills"),
                                        kv_str("brazilian", "Abates Totais"),
                                    ],
                                )],
                            ),
                        ],
                    ),
                    kv_obj(
                        "2",
                        vec![
                            kv_str("type", "FLOAT"),
                            kv_str("name", "STAT_DISTANCE"),
                            kv_flt("min", 0.0),
                            kv_flt("max", 500.5),
                            kv_flt("default", 1.5),
                            kv_int("permission", 2),
                        ],
                    ),
                    kv_obj(
                        "3",
                        vec![
                            kv_str("type", "AVGRATE"),
                            kv_str("name", "STAT_ACCURACY"),
                            kv_flt("maxchange", 10.0),
                        ],
                    ),
                    kv_obj(
                        "80",
                        vec![
                            kv_str("type", "ACHIEVEMENTS"),
                            kv_obj(
                                "bits",
                                vec![
                                    kv_obj(
                                        "0",
                                        vec![
                                            kv_str("name", "ACH_NORMAL"),
                                            kv_obj(
                                                "display",
                                                vec![
                                                    kv_obj(
                                                        "name",
                                                        vec![
                                                            kv_str("english", "First Blood"),
                                                            kv_str("brazilian", "Primeiro Sangue"),
                                                        ],
                                                    ),
                                                    kv_obj(
                                                        "desc",
                                                        vec![
                                                            kv_str("english", "Defeat 10 enemies"),
                                                            kv_str("brazilian", "Derrote 10 inimigos"),
                                                        ],
                                                    ),
                                                    kv_int("hidden", 0),
                                                    kv_str("icon", "icon_normal.jpg"),
                                                    kv_str("icon_gray", "icon_normal_gray.jpg"),
                                                ],
                                            ),
                                            kv_obj(
                                                "progress",
                                                vec![
                                                    kv_int("min_val", 0),
                                                    kv_int("max_val", 10),
                                                    kv_obj(
                                                        "value",
                                                        vec![
                                                            kv_str("operation", "statvalue"),
                                                            kv_str("operand1", "STAT_KILLS"),
                                                        ],
                                                    ),
                                                ],
                                            ),
                                        ],
                                    ),
                                    kv_obj(
                                        "1",
                                        vec![
                                            kv_str("name", "ACH_HIDDEN_PROTECTED"),
                                            kv_int("permission", 2),
                                            kv_obj(
                                                "display",
                                                vec![
                                                    kv_obj(
                                                        "name",
                                                        vec![kv_str("english", "Secret Boss")],
                                                    ),
                                                    kv_obj(
                                                        "desc",
                                                        vec![kv_str("english", "Defeat secret boss")],
                                                    ),
                                                    kv_int("hidden", 1),
                                                    kv_str("icon", "secret.jpg"),
                                                ],
                                            ),
                                        ],
                                    ),
                                ],
                            ),
                        ],
                    ),
                ],
            )],
        )];
        serialize_kv1_tree(&tree)
    }

    // S-1: Full metadata parsing (normal, hidden, protected, progress, localization, stats)
    #[test]
    fn test_parse_user_game_stats_schema_full_metadata() {
        let bytes = build_sample_schema_bkv();
        let schema = parse_user_game_stats_schema(&bytes, "brazilian").expect("parse schema");

        assert_eq!(schema.app_id, 232090);
        assert_eq!(schema.achievements.len(), 2);
        assert_eq!(schema.stats.len(), 3);

        let a0 = &schema.achievements[0];
        assert_eq!(a0.stat_id, 80);
        assert_eq!(a0.bit, 0);
        assert_eq!(a0.api_name, "ACH_NORMAL");
        assert_eq!(a0.display_name, "Primeiro Sangue");
        assert_eq!(a0.description, "Derrote 10 inimigos");
        assert!(!a0.hidden);
        assert!(!a0.protected);
        assert_eq!(a0.permission, 0);
        assert_eq!(a0.icon, "icon_normal.jpg");
        assert_eq!(a0.icon_gray, "icon_normal_gray.jpg");
        let prog = a0.progress.as_ref().expect("progress expected");
        assert_eq!(prog.stat_name, "STAT_KILLS");
        assert_eq!(prog.min_val, 0.0);
        assert_eq!(prog.max_val, 10.0);

        let a1 = &schema.achievements[1];
        assert_eq!(a1.stat_id, 80);
        assert_eq!(a1.bit, 1);
        assert_eq!(a1.api_name, "ACH_HIDDEN_PROTECTED");
        assert_eq!(a1.display_name, "Secret Boss"); // fallback to english
        assert!(a1.hidden);
        assert!(a1.protected);
        assert_eq!(a1.permission, 2);
        assert!(a1.progress.is_none());

        let s0 = &schema.stats[0];
        assert_eq!(s0.stat_id, 1);
        assert_eq!(s0.api_name, "STAT_KILLS");
        assert_eq!(s0.display_name, "Abates Totais");
        assert_eq!(s0.stat_type, StatValueType::Integer);
        assert_eq!(s0.min_val, Some(0.0));
        assert_eq!(s0.max_val, Some(1000.0));
        assert!(s0.increment_only);
        assert!(!s0.protected);

        let s1 = &schema.stats[1];
        assert_eq!(s1.stat_type, StatValueType::Float);
        assert!(s1.protected);
        assert_eq!(s1.permission, 2);

        let s2 = &schema.stats[2];
        assert_eq!(s2.stat_type, StatValueType::AverageRate);
        assert_eq!(s2.max_change, Some(10.0));
    }

    // S-2: Numeric types (1/2/3/4) and string bounds/flags
    #[test]
    fn test_parse_user_game_stats_schema_numeric_types_and_string_bounds() {
        let tree = vec![kv_obj(
            "440",
            vec![kv_obj(
                "stats",
                vec![
                    kv_obj(
                        "10",
                        vec![
                            kv_int("type", 1),
                            kv_str("name", "NUM_INT"),
                            kv_str("min", "0"),
                            kv_str("max", "100"),
                            kv_str("incrementonly", "1"),
                        ],
                    ),
                    kv_obj(
                        "11",
                        vec![
                            kv_int("type", 2),
                            kv_str("name", "NUM_FLOAT"),
                            kv_str("max", "99.5"),
                        ],
                    ),
                    kv_obj(
                        "12",
                        vec![kv_int("type", 3), kv_str("name", "NUM_AVG")],
                    ),
                    kv_obj(
                        "13",
                        vec![
                            kv_int("type", 4),
                            kv_obj(
                                "bits",
                                vec![kv_obj(
                                    "0",
                                    vec![
                                        kv_str("name", "ACH_STR_HIDDEN"),
                                        kv_obj(
                                            "display",
                                            vec![
                                                kv_str("name", "String Hidden"),
                                                kv_str("hidden", "1"),
                                            ],
                                        ),
                                    ],
                                )],
                            ),
                        ],
                    ),
                ],
            )],
        )];
        let bytes = serialize_kv1_tree(&tree);
        let schema = parse_user_game_stats_schema(&bytes, "english").expect("parse numeric schema");

        assert_eq!(schema.app_id, 440);
        assert_eq!(schema.stats.len(), 3);
        assert_eq!(schema.stats[0].stat_type, StatValueType::Integer);
        assert_eq!(schema.stats[0].max_val, Some(100.0));
        assert!(schema.stats[0].increment_only);
        assert_eq!(schema.stats[1].stat_type, StatValueType::Float);
        assert_eq!(schema.stats[1].max_val, Some(99.5));
        assert_eq!(schema.stats[2].stat_type, StatValueType::AverageRate);

        assert_eq!(schema.achievements.len(), 1);
        assert_eq!(schema.achievements[0].api_name, "ACH_STR_HIDDEN");
        assert!(schema.achievements[0].hidden);
    }

    // S-3: BKV roundtrip preserves unknown sections/keys and updates bits & AchievementTimes
    #[test]
    fn test_bkv_roundtrip_preserves_unknown_sections_and_keys() {
        let schema = parse_user_game_stats_schema(&build_sample_schema_bkv(), "english").unwrap();

        let existing_tree = vec![kv_obj(
            "cache",
            vec![
                kv_int("crc", 0x1234_5678),
                kv_int("PendingChanges", 7),
                kv_obj(
                    "1",
                    vec![
                        kv_int("data", 42),
                        kv_int("state", 3),
                        kv_str("custom_tag", "keep_me"),
                    ],
                ),
                kv_obj(
                    "80",
                    vec![
                        kv_int("data", 0b10), // bit 1 unlocked, bit 0 locked
                        kv_int("pendingbits", 0b10),
                        kv_int("state", 9),
                        kv_obj("AchievementTimes", vec![kv_int("1", 1700000111)]),
                    ],
                ),
            ],
        )];
        let existing_bytes = serialize_kv1_tree(&existing_tree);

        let mut ach_changes = HashMap::new();
        ach_changes.insert("ACH_NORMAL".to_string(), true); // bit 0 unlock
        ach_changes.insert("ACH_HIDDEN_PROTECTED".to_string(), false); // bit 1 lock

        let updated_bytes = apply_changes_to_user_game_stats_bin(
            Some(&existing_bytes),
            &schema,
            &ach_changes,
            &HashMap::new(),
            1750000999,
        )
        .expect("apply BKV changes");

        // Re-parse AST and verify preservation of unknown keys & untouched sections
        let roots = parse_kv1_tree(&updated_bytes).expect("reparse updated BKV");
        let KvValue::Object(ref cache) = roots[0].value else {
            panic!("expected cache object");
        };
        assert_eq!(get_child_u32(cache, "crc"), Some(0x1234_5678));
        assert_eq!(get_child_u32(cache, "PendingChanges"), Some(7));

        let KvValue::Object(ref sec1) = find_child(cache, "1").unwrap().value else {
            panic!("expected section 1");
        };
        assert_eq!(get_child_u32(sec1, "data"), Some(42));
        assert_eq!(get_child_u32(sec1, "state"), Some(3));
        assert_eq!(get_child_str(sec1, "custom_tag").as_deref(), Some("keep_me"));

        let KvValue::Object(ref sec80) = find_child(cache, "80").unwrap().value else {
            panic!("expected section 80");
        };
        assert_eq!(get_child_u32(sec80, "state"), Some(9));
        assert_eq!(get_child_u32(sec80, "data"), Some(0b01));
        assert_eq!(get_child_u32(sec80, "pendingbits"), Some(0b01));

        let KvValue::Object(ref times) = find_child(sec80, "AchievementTimes").unwrap().value else {
            panic!("expected AchievementTimes");
        };
        assert_eq!(get_child_u32(times, "0"), Some(1750000999));
        assert!(find_child(times, "1").is_none(), "locked bit timestamp must be removed");

        // Also validate via read_user_game_stats_bin
        let state = read_user_game_stats_bin(&updated_bytes, &schema).expect("read state");
        assert_eq!(state.achievements.get("ACH_NORMAL"), Some(&(true, 1750000999)));
        assert_eq!(state.achievements.get("ACH_HIDDEN_PROTECTED"), Some(&(false, 0)));
        assert_eq!(state.stats.get("STAT_KILLS"), Some(&42.0));
    }

    // S-4: Apply stat changes (Integer & Float) and read back exact values
    #[test]
    fn test_bkv_apply_stat_changes_int_and_float() {
        let schema = parse_user_game_stats_schema(&build_sample_schema_bkv(), "english").unwrap();
        let mut stat_changes = HashMap::new();
        stat_changes.insert("STAT_KILLS".to_string(), 250.0);
        stat_changes.insert("STAT_DISTANCE".to_string(), 123.75);

        let bin = apply_changes_to_user_game_stats_bin(
            None,
            &schema,
            &HashMap::new(),
            &stat_changes,
            1750001000,
        )
        .expect("apply stat changes");

        let state = read_user_game_stats_bin(&bin, &schema).expect("read stats back");
        assert_eq!(state.stats.get("STAT_KILLS"), Some(&250.0));
        let dist = *state.stats.get("STAT_DISTANCE").unwrap();
        assert!((dist - 123.75).abs() < 1e-4, "expected 123.75, got {}", dist);
    }

    // S-5: Atomic write with backup creates .bak, updates target, cleans .ck_tmp
    #[test]
    fn test_write_file_atomic_with_backup_creates_bak_and_updates_target() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "chronokeep_stats_s5_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("UserGameStats_123_232090.bin");
        fs::write(&target, b"OLD_BKV_BYTES").unwrap();

        write_file_atomic_with_backup(&target, b"NEW_BKV_BYTES").expect("atomic write");

        let bak = dir.join("UserGameStats_123_232090.bin.bak");
        let tmp = dir.join("UserGameStats_123_232090.bin.ck_tmp");
        assert_eq!(fs::read(&bak).unwrap(), b"OLD_BKV_BYTES");
        assert_eq!(fs::read(&target).unwrap(), b"NEW_BKV_BYTES");
        assert!(!tmp.exists(), ".ck_tmp must not remain after commit");

        let _ = fs::remove_dir_all(&dir);
    }

    // S-6: Authoritative manual lock prevents revert by older cloud/non-manual unlocked record
    #[test]
    fn test_merge_authoritative_manual_lock_prevents_revert() {
        let manual_locked = GameStatsData {
            app_id: 232090,
            account_id: 1,
            manual_revision: 2000,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: false,
                unlock_time: 0,
                manual_override: true,
                manual_updated_at: 2000,
            }],
            ..Default::default()
        };
        let old_cloud = GameStatsData {
            app_id: 232090,
            account_id: 1,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 1500,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };

        let mut a = manual_locked.clone();
        a.merge_with(&old_cloud);
        assert!(!a.achievements[0].unlocked);
        assert!(a.achievements[0].manual_override);
        assert_eq!(a.achievements[0].manual_updated_at, 2000);

        let mut b = old_cloud.clone();
        b.merge_with(&manual_locked);
        assert!(!b.achievements[0].unlocked);
        assert!(b.achievements[0].manual_override);
        assert_eq!(b.achievements[0].manual_updated_at, 2000);
    }

    // S-7: LWW between two manual edits (higher manual_updated_at & manual_revision win)
    #[test]
    fn test_merge_authoritative_lww_newer_manual_edit_wins() {
        let older_lock = GameStatsData {
            app_id: 232090,
            account_id: 1,
            manual_revision: 2000,
            raw_user_game_stats_b64: Some("T0xEX0JJTg==".into()),
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: false,
                unlock_time: 0,
                manual_override: true,
                manual_updated_at: 2000,
            }],
            ..Default::default()
        };
        let newer_unlock = GameStatsData {
            app_id: 232090,
            account_id: 1,
            manual_revision: 3000,
            raw_user_game_stats_b64: Some("TkVXX0JJTg==".into()),
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 3000,
                manual_override: true,
                manual_updated_at: 3000,
            }],
            ..Default::default()
        };

        let mut m1 = older_lock.clone();
        m1.merge_with(&newer_unlock);
        assert!(m1.achievements[0].unlocked);
        assert_eq!(m1.achievements[0].manual_updated_at, 3000);
        assert_eq!(m1.manual_revision, 3000);
        assert_eq!(m1.raw_user_game_stats_b64.as_deref(), Some("TkVXX0JJTg=="));

        let mut m2 = newer_unlock.clone();
        m2.merge_with(&older_lock);
        assert!(m2.achievements[0].unlocked);
        assert_eq!(m2.achievements[0].manual_updated_at, 3000);
        assert_eq!(m2.manual_revision, 3000);
        assert_eq!(m2.raw_user_game_stats_b64.as_deref(), Some("TkVXX0JJTg=="));
    }

    // S-8: Re-unlock in-game strictly after manual lock restores unlocked state
    #[test]
    fn test_merge_authoritative_ingame_reunlock_after_manual_lock() {
        let manual_locked = GameStatsData {
            app_id: 232090,
            account_id: 1,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: false,
                unlock_time: 0,
                manual_override: true,
                manual_updated_at: 2000,
            }],
            ..Default::default()
        };
        let ingame_reunlock = GameStatsData {
            app_id: 232090,
            account_id: 1,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_1".into(),
                stat_id: 80,
                bit: 0,
                unlocked: true,
                unlock_time: 2500,
                manual_override: false,
                manual_updated_at: 0,
            }],
            ..Default::default()
        };

        let mut m1 = manual_locked.clone();
        m1.merge_with(&ingame_reunlock);
        assert!(m1.achievements[0].unlocked);
        assert_eq!(m1.achievements[0].unlock_time, 2500);
        assert!(!m1.achievements[0].manual_override);

        let mut m2 = ingame_reunlock.clone();
        m2.merge_with(&manual_locked);
        assert!(m2.achievements[0].unlocked);
        assert_eq!(m2.achievements[0].unlock_time, 2500);
        assert!(!m2.achievements[0].manual_override);
    }

    // S-9: Legacy stats.json backward compatibility
    #[test]
    fn test_stats_json_legacy_backward_compatibility() {
        let legacy_json = r#"{
            "app_id": 3010850,
            "account_id": 123,
            "playtime_minutes": 40,
            "achievements": [
                { "id": "ACH_OLD", "stat_id": 1, "bit": 0, "unlocked": true, "unlock_time": 900 }
            ]
        }"#;
        let mut legacy: GameStatsData =
            serde_json::from_str(legacy_json).expect("deserialize legacy stats.json");
        assert_eq!(legacy.manual_revision, 0);
        assert!(!legacy.achievements[0].manual_override);
        assert_eq!(legacy.achievements[0].manual_updated_at, 0);

        let other_locked_non_manual = GameStatsData {
            app_id: 3010850,
            account_id: 123,
            achievements: vec![AchievementUnlockRecord {
                id: "ACH_OLD".into(),
                stat_id: 1,
                bit: 0,
                unlocked: false,
                unlock_time: 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        legacy.merge_with(&other_locked_non_manual);
        assert!(legacy.achievements[0].unlocked, "classic monotonic merge preserved");
    }

    // S-10: update_librarycache_json clears bAchieved/rtUnlocked on manual lock
    #[test]
    fn test_update_librarycache_json_manual_lock_clears_achieved() {
        let mock_json = r#"[
            ["achievements", {
                "data": {
                    "vecHighlight": [
                        { "strID": "ACH_01", "bAchieved": true, "rtUnlocked": 1730500000 },
                        { "strID": "ACH_02", "bAchieved": true, "rtUnlocked": 1730500050 }
                    ],
                    "vecAchievedHidden": [],
                    "vecUnachieved": [],
                    "nAchieved": 2
                }
            }]
        ]"#;

        let achs = vec![AchievementUnlockRecord {
            id: "ACH_01".into(),
            stat_id: 1,
            bit: 0,
            unlocked: false,
            unlock_time: 0,
            manual_override: true,
            manual_updated_at: 1750000000,
        }];

        let updated = update_librarycache_json(mock_json, &achs).expect("update librarycache");
        let parsed: serde_json::Value = serde_json::from_str(&updated).unwrap();
        let data = &parsed[0][1]["data"];
        assert_eq!(data["nAchieved"].as_u64(), Some(1));
        assert_eq!(data["vecHighlight"][0]["bAchieved"].as_bool(), Some(false));
        assert_eq!(data["vecHighlight"][0]["rtUnlocked"].as_u64(), Some(0));
        assert_eq!(data["vecHighlight"][1]["bAchieved"].as_bool(), Some(true));
    }

    // E2-S1: Authoritative manual stat reduction & ResetAllStats resist older cloud merge, LWW between manual edits
    #[test]
    fn test_stat_record_merge_authoritative_manual_reduction_and_lww() {
        let manual_reduced = GameStatsData {
            app_id: 232090,
            account_id: 1,
            manual_revision: 2000,
            stats: vec![
                StatRecord {
                    stat_id: 1,
                    value: 20,
                    is_float: false,
                    manual_override: true,
                    manual_updated_at: 2000,
                },
                StatRecord {
                    stat_id: 2,
                    value: 0.0_f32.to_bits(),
                    is_float: true,
                    manual_override: true,
                    manual_updated_at: 2000,
                },
            ],
            ..Default::default()
        };

        let old_cloud = GameStatsData {
            app_id: 232090,
            account_id: 1,
            stats: vec![
                StatRecord {
                    stat_id: 1,
                    value: 100,
                    is_float: false,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                StatRecord {
                    stat_id: 2,
                    value: 250.5_f32.to_bits(),
                    is_float: true,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            ..Default::default()
        };

        // Both merge directions keep the reduced/reset manual values
        let mut a = manual_reduced.clone();
        a.merge_with(&old_cloud);
        assert_eq!(a.stats[0].value, 20);
        assert!(a.stats[0].manual_override);
        assert_eq!(f32::from_bits(a.stats[1].value), 0.0);
        assert!(a.stats[1].manual_override);

        let mut b = old_cloud.clone();
        b.merge_with(&manual_reduced);
        assert_eq!(b.stats[0].value, 20);
        assert!(b.stats[0].manual_override);
        assert_eq!(f32::from_bits(b.stats[1].value), 0.0);
        assert!(b.stats[1].manual_override);

        // LWW between two manual edits: newer timestamp wins in both directions
        let newer_manual = GameStatsData {
            app_id: 232090,
            account_id: 1,
            manual_revision: 3000,
            stats: vec![StatRecord {
                stat_id: 1,
                value: 5,
                is_float: false,
                manual_override: true,
                manual_updated_at: 3000,
            }],
            ..Default::default()
        };
        let mut lww1 = manual_reduced.clone();
        lww1.merge_with(&newer_manual);
        assert_eq!(lww1.stats[0].value, 5);
        assert_eq!(lww1.stats[0].manual_updated_at, 3000);

        let mut lww2 = newer_manual.clone();
        lww2.merge_with(&manual_reduced);
        assert_eq!(lww2.stats[0].value, 5);
        assert_eq!(lww2.stats[0].manual_updated_at, 3000);
    }

    // E2-S2: Non-manual merge compares typed f32 and signed i32 (not raw u32::max)
    #[test]
    fn test_stat_record_merge_typed_float_and_signed_int() {
        let mut d1 = GameStatsData {
            app_id: 232090,
            account_id: 1,
            stats: vec![
                StatRecord {
                    stat_id: 1,
                    value: (-10_i32) as u32,
                    is_float: false,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                StatRecord {
                    stat_id: 2,
                    value: (-5.5_f32).to_bits(),
                    is_float: true,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                StatRecord {
                    stat_id: 3,
                    value: 1.5_f32.to_bits(),
                    is_float: true,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            ..Default::default()
        };

        let d2 = GameStatsData {
            app_id: 232090,
            account_id: 1,
            stats: vec![
                StatRecord {
                    stat_id: 1,
                    value: 5_i32 as u32,
                    is_float: false,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                StatRecord {
                    stat_id: 2,
                    value: 12.25_f32.to_bits(),
                    is_float: true,
                    manual_override: false,
                    manual_updated_at: 0,
                },
                StatRecord {
                    stat_id: 3,
                    value: 2.75_f32.to_bits(),
                    is_float: true,
                    manual_override: false,
                    manual_updated_at: 0,
                },
            ],
            ..Default::default()
        };

        d1.merge_with(&d2);
        assert_eq!(d1.stats[0].value as i32, 5);
        assert!((f32::from_bits(d1.stats[1].value) - 12.25).abs() < 1e-5);
        assert!((f32::from_bits(d1.stats[2].value) - 2.75).abs() < 1e-5);
    }

    // E2-S3: apply_reset_all_stats_to_user_game_stats_bin (achievements_too = false) resets stats to default_val and preserves achievements & extra sections
    #[test]
    fn test_apply_reset_all_stats_bkv_stats_only_preserves_achievements() {
        let schema = parse_user_game_stats_schema(&build_sample_schema_bkv(), "english").unwrap();
        let existing_tree = vec![kv_obj(
            "cache",
            vec![
                kv_int("crc", 0x55AA_1234),
                kv_int("PendingChanges", 3),
                kv_obj(
                    "1",
                    vec![kv_int("data", 450), kv_str("extra_key", "preserved")],
                ),
                kv_obj(
                    "2",
                    vec![kv_int("data", 320.25_f32.to_bits() as i32)],
                ),
                kv_obj(
                    "3",
                    vec![kv_int("data", 88.5_f32.to_bits() as i32)],
                ),
                kv_obj(
                    "80",
                    vec![
                        kv_int("data", 0b11),
                        kv_int("pendingbits", 0b11),
                        kv_obj(
                            "AchievementTimes",
                            vec![kv_int("0", 1700000100), kv_int("1", 1700000200)],
                        ),
                    ],
                ),
            ],
        )];
        let existing_bytes = serialize_kv1_tree(&existing_tree);

        let reset_bytes =
            apply_reset_all_stats_to_user_game_stats_bin(Some(&existing_bytes), &schema, false)
                .expect("reset stats only");

        let state = read_user_game_stats_bin(&reset_bytes, &schema).expect("read reset state");
        assert_eq!(state.stats.get("STAT_KILLS"), Some(&0.0));
        // STAT_DISTANCE has default_val = 1.5 in build_sample_schema_bkv()
        assert!((state.stats["STAT_DISTANCE"] - 1.5).abs() < 1e-4);
        assert!((state.stats["STAT_ACCURACY"] - 0.0).abs() < 1e-4);

        // Achievements & timestamps preserved completely
        assert_eq!(state.achievements.get("ACH_NORMAL"), Some(&(true, 1700000100)));
        assert_eq!(
            state.achievements.get("ACH_HIDDEN_PROTECTED"),
            Some(&(true, 1700000200))
        );

        let roots = parse_kv1_tree(&reset_bytes).unwrap();
        let KvValue::Object(ref cache) = roots[0].value else {
            panic!("expected cache");
        };
        assert_eq!(get_child_u32(cache, "crc"), Some(0x55AA_1234));
        let KvValue::Object(ref sec1) = find_child(cache, "1").unwrap().value else {
            panic!("expected sec1");
        };
        assert_eq!(get_child_str(sec1, "extra_key").as_deref(), Some("preserved"));
    }

    // E2-S4: apply_reset_all_stats_to_user_game_stats_bin (achievements_too = true) resets stats, clears achievement bits, pendingbits, and AchievementTimes
    #[test]
    fn test_apply_reset_all_stats_bkv_with_achievements_clears_bits_and_times() {
        let schema = parse_user_game_stats_schema(&build_sample_schema_bkv(), "english").unwrap();
        let existing_tree = vec![kv_obj(
            "cache",
            vec![
                kv_int("crc", 0x1122_3344),
                kv_obj("1", vec![kv_int("data", 999)]),
                kv_obj("2", vec![kv_int("data", 400.0_f32.to_bits() as i32)]),
                kv_obj(
                    "80",
                    vec![
                        kv_int("data", 0b11),
                        kv_int("pendingbits", 0b11),
                        kv_obj(
                            "AchievementTimes",
                            vec![kv_int("0", 1700000100), kv_int("1", 1700000200)],
                        ),
                    ],
                ),
            ],
        )];
        let existing_bytes = serialize_kv1_tree(&existing_tree);

        let reset_bytes =
            apply_reset_all_stats_to_user_game_stats_bin(Some(&existing_bytes), &schema, true)
                .expect("reset stats and achievements");

        let state = read_user_game_stats_bin(&reset_bytes, &schema).expect("read reset state");
        assert_eq!(state.stats.get("STAT_KILLS"), Some(&0.0));
        assert!((state.stats["STAT_DISTANCE"] - 1.5).abs() < 1e-4);
        assert_eq!(state.achievements.get("ACH_NORMAL"), Some(&(false, 0)));
        assert_eq!(
            state.achievements.get("ACH_HIDDEN_PROTECTED"),
            Some(&(false, 0))
        );

        let roots = parse_kv1_tree(&reset_bytes).unwrap();
        let KvValue::Object(ref cache) = roots[0].value else {
            panic!("expected cache");
        };
        let KvValue::Object(ref sec80) = find_child(cache, "80").unwrap().value else {
            panic!("expected sec80");
        };
        assert_eq!(get_child_u32(sec80, "data"), Some(0));
        assert_eq!(get_child_u32(sec80, "pendingbits"), Some(0));
        let KvValue::Object(ref times) = find_child(sec80, "AchievementTimes").unwrap().value else {
            panic!("expected AchievementTimes");
        };
        assert!(times.is_empty());
    }

    // E2-S5: Legacy stats.json StatRecord without new fields deserializes and merges cleanly
    #[test]
    fn test_stat_record_legacy_json_backward_compatibility() {
        let legacy_json = r#"{
            "app_id": 232090,
            "account_id": 123,
            "stats": [
                { "stat_id": 1, "value": 42 }
            ]
        }"#;
        let mut legacy: GameStatsData =
            serde_json::from_str(legacy_json).expect("deserialize legacy stat json");
        assert_eq!(legacy.stats.len(), 1);
        assert_eq!(legacy.stats[0].stat_id, 1);
        assert_eq!(legacy.stats[0].value, 42);
        assert!(!legacy.stats[0].is_float);
        assert!(!legacy.stats[0].manual_override);
        assert_eq!(legacy.stats[0].manual_updated_at, 0);

        let higher_non_manual = GameStatsData {
            app_id: 232090,
            account_id: 123,
            stats: vec![StatRecord {
                stat_id: 1,
                value: 80,
                ..Default::default()
            }],
            ..Default::default()
        };
        legacy.merge_with(&higher_non_manual);
        assert_eq!(legacy.stats[0].value, 80);

        let manual_reset = GameStatsData {
            app_id: 232090,
            account_id: 123,
            manual_revision: 5000,
            stats: vec![StatRecord {
                stat_id: 1,
                value: 0,
                is_float: false,
                manual_override: true,
                manual_updated_at: 5000,
            }],
            ..Default::default()
        };
        legacy.merge_with(&manual_reset);
        assert_eq!(legacy.stats[0].value, 0);
        assert!(legacy.stats[0].manual_override);
    }

    #[test]
    fn test_s5_canonical_content_sha256_ignores_updated_at_and_ordering_but_detects_real_changes() {
        let base = GameStatsData {
            app_id: 457140,
            account_id: 182447275,
            playtime_minutes: 320,
            playtime_windows: 320,
            last_played_ts: 1730500000,
            stats: vec![
                StatRecord { stat_id: 2, value: 10, ..Default::default() },
                StatRecord { stat_id: 1, value: 5, ..Default::default() },
            ],
            achievements: vec![
                AchievementUnlockRecord {
                    id: "ACH_B".into(),
                    stat_id: 1,
                    bit: 1,
                    unlocked: false,
                    unlock_time: 0,
                    ..Default::default()
                },
                AchievementUnlockRecord {
                    id: "ACH_A".into(),
                    stat_id: 1,
                    bit: 0,
                    unlocked: true,
                    unlock_time: 1730400000,
                    ..Default::default()
                },
            ],
            schema_b64: Some("c2NoZW1h".into()),
            raw_user_game_stats_b64: Some("cmF3".into()),
            librarycache_achievements_b64: Some("bGli".into()),
            updated_at: 1730500001,
            ..Default::default()
        };

        let reordered_different_ts = GameStatsData {
            updated_at: 1730999999,
            stats: vec![
                StatRecord { stat_id: 1, value: 5, ..Default::default() },
                StatRecord { stat_id: 2, value: 10, ..Default::default() },
            ],
            achievements: vec![
                base.achievements[1].clone(),
                base.achievements[0].clone(),
            ],
            ..base.clone()
        };

        assert_eq!(
            base.canonical_content_sha256(),
            reordered_different_ts.canonical_content_sha256()
        );
        assert!(base.has_same_canonical_content(&reordered_different_ts));

        // Changing playtime_minutes changes digest
        let mut diff_playtime = base.clone();
        diff_playtime.playtime_minutes += 1;
        assert!(!base.has_same_canonical_content(&diff_playtime));

        // Changing last_played_ts changes digest
        let mut diff_last_played = base.clone();
        diff_last_played.last_played_ts += 60;
        assert!(!base.has_same_canonical_content(&diff_last_played));

        // Changing a stat value changes digest
        let mut diff_stat = base.clone();
        diff_stat.stats[0].value += 1;
        assert!(!base.has_same_canonical_content(&diff_stat));

        // Unlocking an achievement changes digest
        let mut diff_ach = base.clone();
        diff_ach.achievements[0].unlocked = true;
        diff_ach.achievements[0].unlock_time = 1730600000;
        assert!(!base.has_same_canonical_content(&diff_ach));
    }

    #[test]
    fn test_a2_manual_override_unfreezes_after_newer_gameplay_and_advances_bkv() {
        let mut vault = GameStatsData {
            app_id: 232090,
            account_id: 12345,
            manual_revision: 5000,
            raw_user_game_stats_b64: Some("T0xEX0JLVg==".into()),
            stats: vec![StatRecord {
                stat_id: 1,
                value: 0,
                is_float: false,
                manual_override: true,
                manual_updated_at: 5000,
            }],
            ..Default::default()
        };

        // Older / stale snapshot (obs_ts <= 5000) must NOT overwrite manual reset
        let stale = GameStatsData {
            app_id: 232090,
            account_id: 12345,
            last_played_ts: 4000,
            stats_bin_mtime: 4000,
            raw_user_game_stats_b64: Some("U1RBTEVfQktW".into()),
            stats: vec![StatRecord {
                stat_id: 1,
                value: 999,
                ..Default::default()
            }],
            ..Default::default()
        };
        vault.merge_with(&stale);
        assert_eq!(vault.stats[0].value, 0);
        assert!(vault.stats[0].manual_override);
        assert_eq!(vault.raw_user_game_stats_b64.as_deref(), Some("T0xEX0JLVg=="));

        // Newer gameplay session (stats_bin_mtime = 6000 > 5000) must unfreeze stat and advance BKV
        let newer_play = GameStatsData {
            app_id: 232090,
            account_id: 12345,
            last_played_ts: 6000,
            stats_bin_mtime: 6000,
            raw_user_game_stats_b64: Some("TkVXX0JLVg==".into()),
            stats: vec![StatRecord {
                stat_id: 1,
                value: 25,
                ..Default::default()
            }],
            ..Default::default()
        };
        vault.merge_with(&newer_play);
        assert_eq!(vault.stats[0].value, 25);
        assert!(!vault.stats[0].manual_override);
        assert_eq!(vault.raw_user_game_stats_b64.as_deref(), Some("TkVXX0JLVg=="));
    }

    #[test]
    fn test_a4_read_user_game_stats_bin_decodes_bkv_float32_losslessly() {
        let schema_bytes = build_sample_schema_bkv();
        let schema = parse_user_game_stats_schema(&schema_bytes, "english").unwrap();

        let bkv_tree = vec![kv_obj(
            "cache",
            vec![
                kv_obj("2", vec![kv_flt("data", 123.75)]),
                kv_obj("3", vec![kv_flt("data", -4.5)]),
            ],
        )];
        let bytes = serialize_kv1_tree(&bkv_tree);
        let state = read_user_game_stats_bin(&bytes, &schema).unwrap();

        let dist = *state.stats.get("STAT_DISTANCE").expect("STAT_DISTANCE");
        let acc = *state.stats.get("STAT_ACCURACY").expect("STAT_ACCURACY");
        assert!((dist - 123.75).abs() < 1e-4, "expected 123.75, got {}", dist);
        assert!((acc - (-4.5)).abs() < 1e-4, "expected -4.5, got {}", acc);
    }
}
