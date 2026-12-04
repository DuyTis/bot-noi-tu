//! ============================================================
//!  BOT NỐI TỪ TIẾNG VIỆT — DISCORD (bản Rust)
//! ============================================================
//! Nguồn ngữ liệu (chỉ 2 nguồn):
//!   1. https://github.com/undertheseanlp/dictionary
//!      (dictionary/words.txt — mỗi dòng 1 JSON: {"text": "...", "source": [...]})
//!   2. https://github.com/lvdat/phobo-contribute-words
//!      (accepted-words.txt — mỗi dòng 1 từ)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rand::seq::SliceRandom;
use rand::thread_rng;
use serde::{Deserialize, Serialize};
use serenity::all::{
    ActivityData, ChannelId, Client, Colour, Context, CreateEmbed, CreateEmbedFooter,
    CreateMessage, EditMessage, EventHandler, GatewayIntents, Message, Ready,
};
use serenity::async_trait;
use tokio::sync::{Mutex as AsyncMutex, RwLock};
use unicode_normalization::UnicodeNormalization;

// ============================================================
// CẤU HÌNH
// ============================================================
const UNDERTHESEA_URL: &str =
    "https://raw.githubusercontent.com/undertheseanlp/dictionary/master/dictionary/words.txt";
const PHOBO_URL: &str =
    "https://raw.githubusercontent.com/lvdat/phobo-contribute-words/main/accepted-words.txt";

const CACHE_FILE: &str = "words_cache.json";
const CACHE_MAX_AGE_DAYS: u64 = 7;
/// Tăng số này (so với bản Python = 46) để bỏ cache cũ chứa từ của các nguồn đã gỡ.
const DICT_VERSION: u32 = 47;

const ECONOMY_FILE: &str = "economy.json";
const LEADERBOARD_FILE: &str = "leaderboard.json";

const WIN_SCORE: u32 = 10;
const WIN_REWARD_XU: i64 = 5_000_000;
const HINT_BASE_COST: i64 = 200_000;
const HINT_MAX_PER_GAME: u32 = 3;
const HINT_MULTIPLIER: i64 = 2;

const COLOR_BLUE: u32 = 0x3498db;
const COLOR_GOLD: u32 = 0xf1c40f;
const COLOR_PURPLE: u32 = 0x9b59b6;
const COLOR_GREEN: u32 = 0x2ecc71;

// ============================================================
// TIỆN ÍCH CHUỖI
// ============================================================
fn normalize(text: &str) -> String {
    text.nfc().collect()
}

/// Chuẩn hoá 1 mục từ điển; chỉ nhận từ ghép đúng 2 âm tiết, toàn chữ cái.
fn clean_word(raw: &str) -> Option<String> {
    let w = normalize(raw.trim()).to_lowercase();
    if w.contains('-') || w.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    let parts: Vec<&str> = w.split_whitespace().collect();
    if parts.len() != 2 {
        return None;
    }
    if !parts.iter().all(|p| p.chars().all(|c| c.is_alphabetic())) {
        return None;
    }
    Some(format!("{} {}", parts[0], parts[1]))
}

/// 1234567 -> "1,234,567"
fn fmt_num(n: i64) -> String {
    let s = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

fn display_name(msg: &Message) -> String {
    msg.member
        .as_ref()
        .and_then(|m| m.nick.clone())
        .or_else(|| msg.author.global_name.clone())
        .unwrap_or_else(|| msg.author.name.clone())
}

// ============================================================
// TỪ ĐIỂN
// ============================================================
#[derive(Default)]
struct Dict {
    set: HashSet<String>,
    list: Vec<String>,
    by_first: HashMap<String, Vec<String>>,
}

impl Dict {
    fn new(words: Vec<String>) -> Self {
        let set: HashSet<String> = words.into_iter().collect();
        let mut list: Vec<String> = set.iter().cloned().collect();
        list.sort();
        let mut by_first: HashMap<String, Vec<String>> = HashMap::new();
        for w in &list {
            if let Some(first) = w.split(' ').next() {
                by_first.entry(first.to_string()).or_default().push(w.clone());
            }
        }
        Dict { set, list, by_first }
    }

    fn is_ready(&self) -> bool {
        !self.list.is_empty()
    }

    fn has_remaining(&self, syllable: &str, used: &HashSet<String>) -> bool {
        self.by_first
            .get(syllable)
            .map_or(false, |v| v.iter().any(|w| !used.contains(w)))
    }

    /// Chọn từ mở đầu sao cho âm tiết cuối vẫn còn từ để nối.
    fn pick_start(&self) -> Option<String> {
        let mut rng = thread_rng();
        for _ in 0..500 {
            let w = self.list.choose(&mut rng)?;
            let last = w.split(' ').nth(1)?;
            let mut used = HashSet::new();
            used.insert(w.clone());
            if self.has_remaining(last, &used) {
                return Some(w.clone());
            }
        }
        None
    }
}

// ----- Tải nguồn -----
async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let mut last_err = String::new();
    for attempt in 1..=3 {
        match client.get(url).send().await {
            Ok(resp) => match resp.error_for_status() {
                Ok(resp) => match resp.text().await {
                    Ok(t) => return Ok(t),
                    Err(e) => last_err = e.to_string(),
                },
                Err(e) => last_err = e.to_string(),
            },
            Err(e) => last_err = e.to_string(),
        }
        eprintln!("   ⚠️  Lần thử {attempt} thất bại ({last_err}), thử lại sau 2 giây...");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Err(last_err)
}

#[derive(Deserialize)]
struct UnderTheSeaEntry {
    text: String,
}

fn parse_undertheseanlp(raw: &str) -> HashSet<String> {
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let entry: UnderTheSeaEntry = serde_json::from_str(line).ok()?;
            clean_word(&entry.text)
        })
        .collect()
}

fn parse_phobo(raw: &str) -> HashSet<String> {
    raw.lines().filter_map(clean_word).collect()
}

async fn build_dictionary(client: &reqwest::Client) -> Result<Vec<String>, String> {
    let mut merged: HashSet<String> = HashSet::new();

    println!("⬇️  Đang tải undertheseanlp/dictionary...");
    match fetch_text(client, UNDERTHESEA_URL).await {
        Ok(raw) => {
            let w = parse_undertheseanlp(&raw);
            println!("   ✅ undertheseanlp: {} từ.", w.len());
            merged.extend(w);
        }
        Err(e) => eprintln!("⚠️  Không tải được undertheseanlp: {e}"),
    }

    println!("⬇️  Đang tải lvdat/phobo-contribute-words...");
    match fetch_text(client, PHOBO_URL).await {
        Ok(raw) => {
            let w = parse_phobo(&raw);
            println!("   ✅ phobo-contribute-words: {} từ.", w.len());
            merged.extend(w);
        }
        Err(e) => eprintln!("⚠️  Không tải được phobo-contribute-words: {e}"),
    }

    println!("📂 Đang đọc minhqnd_words.txt...");
    match std::fs::read_to_string("minhqnd_words.txt") {
        Ok(content) => {
            let w: std::collections::HashSet<String> = content.lines().filter_map(clean_word).collect();
            println!("   ✅ minhqnd (local text): {} từ.", w.len());
            merged.extend(w);
        }
        Err(e) => eprintln!("⚠️  Không đọc được file minhqnd_words.txt: {e}"),
    }

    if merged.is_empty() {
        return Err("Không tải được bất kỳ nguồn từ điển nào!".to_string());
    }
    let mut result: Vec<String> = merged.into_iter().collect();
    result.sort();
    println!("🎉 Tổng số từ sau khi gộp + loại trùng: {} từ.", result.len());
    Ok(result)
}

// ----- Cache -----
#[derive(Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    words: Vec<String>,
}

fn is_cache_fresh() -> bool {
    fs::metadata(CACHE_FILE)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map_or(false, |age| age < Duration::from_secs(CACHE_MAX_AGE_DAYS * 86_400))
}

fn read_cache() -> Option<Vec<String>> {
    let s = fs::read_to_string(CACHE_FILE).ok()?;
    let c: CacheFile = serde_json::from_str(&s).ok()?;
    if c.version != DICT_VERSION {
        return None;
    }
    Some(c.words)
}

fn write_cache(words: &[String]) {
    let c = CacheFile { version: DICT_VERSION, words: words.to_vec() };
    match serde_json::to_string(&c) {
        Ok(s) => {
            if let Err(e) = fs::write(CACHE_FILE, s) {
                eprintln!("⚠️  Không ghi được cache: {e}");
            }
        }
        Err(e) => eprintln!("⚠️  Không serialize được cache: {e}"),
    }
}

/// Tải đầy đủ -> ghi cache -> thay từ điển đang dùng. Trả về số từ.
async fn refresh_dictionary(
    dict: &Arc<RwLock<Dict>>,
    client: &reqwest::Client,
) -> Result<usize, String> {
    let words = build_dictionary(client).await?;
    write_cache(&words);
    let n = words.len();
    let new_dict = Dict::new(words); // dựng index trước, giữ khóa ghi thật ngắn
    *dict.write().await = new_dict;
    Ok(n)
}

// ============================================================
// KINH TẾ + BẢNG XẾP HẠNG (lưu JSON, tương thích file của bản Python)
// ============================================================
static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_files() -> std::sync::MutexGuard<'static, ()> {
    FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn load_json<T: serde::de::DeserializeOwned + Default>(path: &str) -> T {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_json<T: Serialize>(path: &str, value: &T) {
    if let Ok(s) = serde_json::to_string_pretty(value) {
        let tmp = format!("{path}.tmp");
        if fs::write(&tmp, s).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn get_balance(user_id: u64) -> i64 {
    let _g = lock_files();
    let e: HashMap<String, i64> = load_json(ECONOMY_FILE);
    *e.get(&user_id.to_string()).unwrap_or(&0)
}

fn add_xu(user_id: u64, amount: i64) -> i64 {
    let _g = lock_files();
    let mut e: HashMap<String, i64> = load_json(ECONOMY_FILE);
    let bal = e.entry(user_id.to_string()).or_insert(0);
    *bal = bal.saturating_add(amount);
    let out = *bal;
    save_json(ECONOMY_FILE, &e);
    out
}

/// Trừ xu nếu đủ (nguyên tử). true = thành công.
fn try_spend(user_id: u64, cost: i64) -> bool {
    let _g = lock_files();
    let mut e: HashMap<String, i64> = load_json(ECONOMY_FILE);
    let bal = e.entry(user_id.to_string()).or_insert(0);
    if *bal < cost {
        return false;
    }
    *bal -= cost;
    save_json(ECONOMY_FILE, &e);
    true
}

/// Chuyển xu (nguyên tử). Ok((số dư người gửi, số dư người nhận)) hoặc Err(số dư người gửi).
fn transfer(from: u64, to: u64, amount: i64) -> Result<(i64, i64), i64> {
    let _g = lock_files();
    let mut e: HashMap<String, i64> = load_json(ECONOMY_FILE);
    let from_bal = *e.get(&from.to_string()).unwrap_or(&0);
    if from_bal < amount {
        return Err(from_bal);
    }
    let new_from = from_bal - amount;
    e.insert(from.to_string(), new_from);
    let to_entry = e.entry(to.to_string()).or_insert(0);
    *to_entry = to_entry.saturating_add(amount);
    let new_to = *to_entry;
    save_json(ECONOMY_FILE, &e);
    Ok((new_from, new_to))
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct BoardEntry {
    name: String,
    total_score: u64,
}

fn load_leaderboard() -> HashMap<String, BoardEntry> {
    let _g = lock_files();
    load_json(LEADERBOARD_FILE)
}

fn add_leaderboard_point(user_id: u64, name: &str) {
    let _g = lock_files();
    let mut b: HashMap<String, BoardEntry> = load_json(LEADERBOARD_FILE);
    let e = b.entry(user_id.to_string()).or_insert_with(|| BoardEntry {
        name: name.to_string(),
        total_score: 0,
    });
    e.name = name.to_string();
    e.total_score += 1;
    save_json(LEADERBOARD_FILE, &b);
}

// ============================================================
// GAME
// ============================================================
struct Game {
    last_word: String,
    used_words: HashSet<String>,
    scores: HashMap<u64, (String, u32)>,
    last_correct: Option<u64>,
    hint_usage: HashMap<u64, u32>,
}

impl Game {
    fn new(starting_word: String) -> Self {
        let mut used = HashSet::new();
        used.insert(starting_word.clone());
        Game {
            last_word: starting_word,
            used_words: used,
            scores: HashMap::new(),
            last_correct: None,
            hint_usage: HashMap::new(),
        }
    }

    /// Âm tiết mà từ kế tiếp phải bắt đầu bằng.
    fn required(&self) -> &str {
        self.last_word.split(' ').nth(1).unwrap_or("")
    }
}

/// "học" -> "h__"; hiện ngẫu nhiên ~1/3 số ký tự còn lại (giữ nguyên logic bản Python).
fn mask_second_syllable(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    if n <= 1 {
        return s.to_string();
    }
    let remaining = n - 1;
    let num_to_show = if remaining > 1 {
        std::cmp::min(remaining / 3, remaining - 1)
    } else {
        0
    };
    let shown: HashSet<usize> = if num_to_show > 0 {
        let mut rng = thread_rng();
        rand::seq::index::sample(&mut rng, remaining, num_to_show)
            .into_iter()
            .map(|i| i + 1)
            .collect()
    } else {
        HashSet::new()
    };
    let mut out = String::new();
    out.push(chars[0]);
    for (i, c) in chars.iter().enumerate().skip(1) {
        out.push(if shown.contains(&i) { *c } else { '_' });
    }
    out
}

/// Lấy tối đa 3 từ gợi ý đã che bớt. (Hàm đồng bộ để ThreadRng không đi qua điểm .await)
fn pick_hints(dict: &Dict, required: &str, used: &HashSet<String>) -> Vec<String> {
    let candidates: Vec<&String> = dict
        .by_first
        .get(required)
        .map(|v| v.iter().filter(|w| !used.contains(*w)).collect())
        .unwrap_or_default();
    if candidates.is_empty() {
        return Vec::new();
    }
    let sample: Vec<&String> = {
        let mut rng = thread_rng();
        candidates
            .choose_multiple(&mut rng, 3)
            .cloned()
            .collect()
    };
    sample
        .into_iter()
        .filter_map(|w| {
            let mut it = w.split(' ');
            let first = it.next()?;
            let second = it.next()?;
            Some(format!(
                "• **{} {}**  *({} ký tự)*",
                first,
                mask_second_syllable(second),
                second.chars().count()
            ))
        })
        .collect()
}

// ============================================================
// DISCORD
// ============================================================
struct Handler {
    dict: Arc<RwLock<Dict>>,
    games: AsyncMutex<HashMap<ChannelId, Game>>,
    http: reqwest::Client,
    refreshing: Arc<AtomicBool>,
}

async fn say(ctx: &Context, ch: ChannelId, text: impl Into<String>) {
    let _ = ch.say(&ctx.http, text).await;
}

async fn send_embed(ctx: &Context, ch: ChannelId, embed: CreateEmbed) {
    let _ = ch.send_message(&ctx.http, CreateMessage::new().embed(embed)).await;
}

enum WordOutcome {
    Used,
    SameUser,
    WrongStart(String),
    NotInDict,
    Accepted { win: bool },
}

enum HintOutcome {
    NoGame,
    Denied(String),
    NoCandidates(String),
    Ok { lines: Vec<String>, required: String, cost: i64, remaining: u32 },
}

impl Handler {
    async fn begin_new_round(&self, ctx: &Context, channel: ChannelId) {
        let start = {
            let d = self.dict.read().await;
            d.pick_start()
        };
        match start {
            Some(word) => {
                self.games.lock().await.insert(channel, Game::new(word.clone()));
                say(ctx, channel, format!("🎮 **Lượt mới!** Từ đầu: **{word}**")).await;
            }
            None => {
                say(ctx, channel, "⏳ Từ điển chưa sẵn sàng, thử lại sau ít phút nhé!").await;
            }
        }
    }

    // ---------------- Xử lý từ người chơi nhập ----------------
    async fn handle_word(&self, ctx: &Context, msg: &Message) {
        let word = normalize(msg.content.trim()).to_lowercase();
        let parts: Vec<&str> = word.split_whitespace().collect();
        if parts.len() != 2 {
            return;
        }
        let word = format!("{} {}", parts[0], parts[1]);
        let pid = msg.author.id.get();
        let name = display_name(msg);

        let outcome = {
            let mut games = self.games.lock().await;
            let Some(game) = games.get_mut(&msg.channel_id) else {
                return;
            };
            let dict = self.dict.read().await;
            let required = game.required().to_string();

            if game.used_words.contains(&word) {
                WordOutcome::Used
            } else if game.last_correct == Some(pid) {
                WordOutcome::SameUser
            } else if parts[0] != required {
                WordOutcome::WrongStart(required)
            } else if !dict.set.contains(&word) {
                WordOutcome::NotInDict
            } else {
                game.last_word = word.clone();
                game.used_words.insert(word.clone());
                game.last_correct = Some(pid);
                let entry = game.scores.entry(pid).or_insert((name.clone(), 0));
                entry.0 = name.clone();
                entry.1 += 1;
                let score = entry.1;
                let dead_end = !dict.has_remaining(parts[1], &game.used_words);
                WordOutcome::Accepted { win: dead_end || score >= WIN_SCORE }
            }
        };

        match outcome {
            WordOutcome::Used => {
                let _ = msg.react(&ctx.http, '🔄').await;
            }
            WordOutcome::SameUser | WordOutcome::NotInDict => {
                let _ = msg.react(&ctx.http, '❌').await;
            }
            WordOutcome::WrongStart(required) => {
                let _ = msg.react(&ctx.http, '❌').await;
                say(
                    ctx,
                    msg.channel_id,
                    format!("❌ <@{pid}> Phải bắt đầu bằng **`{required}`**!"),
                )
                .await;
            }
            WordOutcome::Accepted { win } => {
                add_leaderboard_point(pid, &name);
                let _ = msg.react(&ctx.http, '✅').await;
                if win {
                    add_xu(pid, WIN_REWARD_XU);
                    say(
                        ctx,
                        msg.channel_id,
                        format!("🏆 **{name}** thắng! Nhận **{} xu**!", fmt_num(WIN_REWARD_XU)),
                    )
                    .await;
                    self.begin_new_round(ctx, msg.channel_id).await;
                }
            }
        }
    }

    // ---------------- Lệnh ----------------
    async fn handle_command(&self, ctx: &Context, msg: &Message, rest: &str) {
        let (cmd, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let args = args.trim();
        let ch = msg.channel_id;

        match cmd.to_lowercase().as_str() {
            "noitu" => self.cmd_noitu(ctx, ch).await,
            "hint" => self.cmd_hint(ctx, msg).await,
            "rank" => self.cmd_rank(ctx, ch).await,
            "stats" => self.cmd_stats(ctx, ch).await,
            "vi" => {
                let uid = msg.author.id.get();
                let bal = get_balance(uid);
                let e = CreateEmbed::new()
                    .title("👛 Ví của bạn")
                    .description(format!("<@{uid}> có **{} xu**.", fmt_num(bal)))
                    .colour(Colour::new(COLOR_GREEN));
                send_embed(ctx, ch, e).await;
            }
            "stop" => self.cmd_stop(ctx, ch).await,
            "give" => self.cmd_give(ctx, msg, args).await,
            "tracuu" => self.cmd_tracuu(ctx, ch, args).await,
            "refresh" => self.cmd_refresh(ctx, msg).await,
            "help" => self.cmd_help(ctx, ch).await,
            _ => {}
        }
    }

    async fn cmd_noitu(&self, ctx: &Context, ch: ChannelId) {
        if self.games.lock().await.contains_key(&ch) {
            say(ctx, ch, "⚠️ Đã có game đang chạy! Dùng `!stop` để kết thúc.").await;
            return;
        }
        if !self.dict.read().await.is_ready() {
            say(ctx, ch, "⏳ Từ điển đang được tải, vui lòng thử lại sau ít phút!").await;
            return;
        }
        self.begin_new_round(ctx, ch).await;
    }

    async fn cmd_hint(&self, ctx: &Context, msg: &Message) {
        let uid = msg.author.id.get();
        let ch = msg.channel_id;

        let outcome = {
            let mut games = self.games.lock().await;
            match games.get_mut(&ch) {
                None => HintOutcome::NoGame,
                Some(game) => {
                    let usage = *game.hint_usage.get(&uid).unwrap_or(&0);
                    if usage >= HINT_MAX_PER_GAME {
                        HintOutcome::Denied(format!(
                            "Bạn đã dùng hết **{HINT_MAX_PER_GAME}** lượt hint!"
                        ))
                    } else {
                        let cost = HINT_BASE_COST * HINT_MULTIPLIER.pow(usage);
                        let balance = get_balance(uid);
                        if balance < cost {
                            HintOutcome::Denied(format!(
                                "Bạn cần **{} xu** (hiện có {} xu)!",
                                fmt_num(cost),
                                fmt_num(balance)
                            ))
                        } else {
                            let required = game.required().to_string();
                            let lines = {
                                let dict = self.dict.read().await;
                                pick_hints(&dict, &required, &game.used_words)
                            };
                            if lines.is_empty() {
                                HintOutcome::NoCandidates(required)
                            } else if !try_spend(uid, cost) {
                                HintOutcome::Denied(format!(
                                    "Bạn cần **{} xu**!",
                                    fmt_num(cost)
                                ))
                            } else {
                                game.hint_usage.insert(uid, usage + 1);
                                HintOutcome::Ok {
                                    lines,
                                    required,
                                    cost,
                                    remaining: HINT_MAX_PER_GAME - (usage + 1),
                                }
                            }
                        }
                    }
                }
            }
        };

        match outcome {
            HintOutcome::NoGame => {
                say(ctx, ch, "❗ Không có game nào đang chạy. Dùng `!noitu` để bắt đầu.").await
            }
            HintOutcome::Denied(m) => say(ctx, ch, format!("❌ {m}")).await,
            HintOutcome::NoCandidates(r) => {
                say(ctx, ch, format!("😅 Hết gợi ý cho âm tiết **`{r}`**!")).await
            }
            HintOutcome::Ok { lines, required, cost, remaining } => {
                let e = CreateEmbed::new()
                    .title("💡 Gợi ý")
                    .description(format!(
                        "Dưới đây là {} từ gợi ý:\n\n{}",
                        lines.len(),
                        lines.join("\n")
                    ))
                    .colour(Colour::new(COLOR_BLUE))
                    .footer(CreateEmbedFooter::new(format!(
                        "Bắt đầu bằng: \"{}\" | Mất {} xu | Còn {} lượt",
                        required,
                        fmt_num(cost),
                        remaining
                    )));
                send_embed(ctx, ch, e).await;
            }
        }
    }

    async fn cmd_rank(&self, ctx: &Context, ch: ChannelId) {
        let board = load_leaderboard();
        if board.is_empty() {
            say(ctx, ch, "📊 Chưa có ai ghi điểm!").await;
            return;
        }
        let mut players: Vec<&BoardEntry> = board.values().collect();
        players.sort_by(|a, b| b.total_score.cmp(&a.total_score));
        let medals = ["🥇", "🥈", "🥉"];
        let lines: Vec<String> = players
            .iter()
            .take(15)
            .enumerate()
            .map(|(i, p)| {
                let icon = if i < 3 { medals[i].to_string() } else { format!("**{}.**", i + 1) };
                format!("{} {}: **{}** điểm", icon, p.name, fmt_num(p.total_score as i64))
            })
            .collect();
        let e = CreateEmbed::new()
            .title("📊 Bảng xếp hạng toàn thời gian")
            .description(lines.join("\n"))
            .colour(Colour::new(COLOR_GOLD));
        send_embed(ctx, ch, e).await;
    }

    async fn cmd_stats(&self, ctx: &Context, ch: ChannelId) {
        let n = self.dict.read().await.list.len();
        let e = CreateEmbed::new()
            .title("📚 Thống kê từ điển")
            .description(format!("Bot hiện có **{}** từ ghép 2 âm tiết.", fmt_num(n as i64)))
            .field(
                "📖 Nguồn từ",
                "• undertheseanlp/dictionary\n• lvdat/phobo-contribute-words",
                false,
            )
            .colour(Colour::new(COLOR_PURPLE));
        send_embed(ctx, ch, e).await;
    }

    async fn cmd_stop(&self, ctx: &Context, ch: ChannelId) {
        let game = self.games.lock().await.remove(&ch);
        let Some(game) = game else {
            say(ctx, ch, "❗ Không có game nào đang chạy.").await;
            return;
        };
        if game.scores.is_empty() {
            say(ctx, ch, "🏁 **Game kết thúc!** Chưa có điểm.").await;
            return;
        }
        let mut scores: Vec<&(String, u32)> = game.scores.values().collect();
        scores.sort_by(|a, b| b.1.cmp(&a.1));
        let lines: Vec<String> = scores
            .iter()
            .take(10)
            .enumerate()
            .map(|(i, (name, s))| format!("{}. {}: **{}** điểm", i + 1, name, s))
            .collect();
        say(ctx, ch, format!("🏁 **Game kết thúc!**\n{}", lines.join("\n"))).await;
    }

    async fn cmd_give(&self, ctx: &Context, msg: &Message, args: &str) {
        let ch = msg.channel_id;
        let usage = "❗ Cú pháp: `!give @người_chơi số_xu`";
        let Some(target) = msg.mentions.first() else {
            say(ctx, ch, usage).await;
            return;
        };
        let Some(amount) = args.split_whitespace().last().and_then(|s| s.parse::<i64>().ok())
        else {
            say(ctx, ch, usage).await;
            return;
        };
        let from = msg.author.id.get();
        let to = target.id.get();

        if amount <= 0 {
            say(ctx, ch, "❌ Số xu phải > 0!").await;
            return;
        }
        if from == to {
            say(ctx, ch, "❌ Không thể chuyển cho chính mình!").await;
            return;
        }
        match transfer(from, to, amount) {
            Err(bal) => {
                say(
                    ctx,
                    ch,
                    format!(
                        "❌ Không đủ xu! Có **{}**, cần **{}**.",
                        fmt_num(bal),
                        fmt_num(amount)
                    ),
                )
                .await;
            }
            Ok((new_from, new_to)) => {
                let e = CreateEmbed::new()
                    .title("✅ Giao dịch thành công!")
                    .colour(Colour::new(COLOR_GREEN))
                    .field(
                        "📤 Người gửi",
                        format!("<@{from}>\nSố dư mới: **{} xu**", fmt_num(new_from)),
                        true,
                    )
                    .field(
                        "📥 Người nhận",
                        format!("<@{to}>\nSố dư mới: **{} xu**", fmt_num(new_to)),
                        true,
                    )
                    .field("💰 Số xu", format!("**{} xu**", fmt_num(amount)), false);
                send_embed(ctx, ch, e).await;
            }
        }
    }

    async fn cmd_tracuu(&self, ctx: &Context, ch: ChannelId, args: &str) {
        let w = normalize(args.trim()).to_lowercase();
        let parts: Vec<&str> = w.split_whitespace().collect();
        if parts.len() != 2 {
            say(ctx, ch, "❗ Vui lòng nhập 1 từ ghép 2 âm tiết. Ví dụ: `!tracuu học sinh`").await;
            return;
        }
        let w = format!("{} {}", parts[0], parts[1]);
        let found = self.dict.read().await.set.contains(&w);
        if found {
            say(ctx, ch, format!("✅ **{w}** có trong từ điển.")).await;
        } else {
            say(ctx, ch, format!("❌ **{w}** không có trong từ điển.")).await;
        }
    }

    async fn cmd_refresh(&self, ctx: &Context, msg: &Message) {
        let ch = msg.channel_id;
        let is_admin = match msg.member(ctx).await {
            Ok(m) => m.permissions(ctx).map(|p| p.administrator()).unwrap_or(false),
            Err(_) => false,
        };
        if !is_admin {
            say(ctx, ch, "🚫 Chỉ **Administrator** mới dùng được lệnh này.").await;
            return;
        }
        if self.refreshing.swap(true, Ordering::SeqCst) {
            say(ctx, ch, "⏳ Từ điển đang được tải lại rồi, đợi chút nhé!").await;
            return;
        }
        let mut status = match ch
            .say(
                &ctx.http,
                "⏳ Đang tải lại từ điển ở **chế độ nền** — bot vẫn hoạt động bình thường, \
                 mình sẽ báo khi xong.",
            )
            .await
        {
            Ok(m) => m,
            Err(_) => {
                self.refreshing.store(false, Ordering::SeqCst);
                return;
            }
        };
        let result = refresh_dictionary(&self.dict, &self.http).await;
        self.refreshing.store(false, Ordering::SeqCst);
        let text = match result {
            Ok(n) => format!("✅ Đã tải lại! Hiện có **{}** từ.", fmt_num(n as i64)),
            Err(e) => format!("❌ Lỗi: {e}"),
        };
        let _ = status.edit(&ctx.http, EditMessage::new().content(text)).await;
    }

    async fn cmd_help(&self, ctx: &Context, ch: ChannelId) {
        let n = self.dict.read().await.list.len();
        let e = CreateEmbed::new()
            .title("📘 Hướng dẫn Bot Nối Từ")
            .colour(Colour::new(COLOR_BLUE))
            .field(
                "🎮 Lệnh chính",
                "`!noitu` — Bắt đầu game mới\n\
                 `!hint` — Gợi ý 3 từ (mất phí)\n\
                 `!rank` — Bảng xếp hạng\n\
                 `!vi` — Kiểm tra xu\n\
                 `!stats` — Số từ trong từ điển\n\
                 `!stop` — Kết thúc game",
                false,
            )
            .field("💰 Giao dịch", "`!give @người_chơi số_xu` — Chuyển xu", false)
            .field(
                "🔧 Lệnh khác",
                "`!tracuu <từ>` — Tra cứu từ\n`!refresh` — (Admin) Tải lại từ điển",
                false,
            )
            .field(
                "💡 Hint",
                format!(
                    "• Lần 1: {}\n• Lần 2: {}\n• Lần 3: {}\n• Tối đa {} lần/ván",
                    fmt_num(HINT_BASE_COST) + " xu",
                    fmt_num(HINT_BASE_COST * HINT_MULTIPLIER) + " xu",
                    fmt_num(HINT_BASE_COST * HINT_MULTIPLIER * HINT_MULTIPLIER) + " xu",
                    HINT_MAX_PER_GAME
                ),
                false,
            )
            .field(
                "🏆 Thắng",
                format!(
                    "Đạt {} điểm HOẶC hết từ nối\nPhần thưởng: **{} xu**",
                    WIN_SCORE,
                    fmt_num(WIN_REWARD_XU)
                ),
                false,
            )
            .footer(CreateEmbedFooter::new(format!("Từ điển: {} từ", fmt_num(n as i64))));
        send_embed(ctx, ch, e).await;
    }
}

#[async_trait]
impl EventHandler for Handler {
    async fn ready(&self, ctx: Context, ready: Ready) {
        println!("🤖 Bot online: {} (ID: {})", ready.user.name, ready.user.id);
        ctx.set_activity(Some(ActivityData::playing("Nối Từ | !noitu để chơi")));
    }

    async fn message(&self, ctx: Context, msg: Message) {
        if msg.author.bot {
            return;
        }
        if let Some(rest) = msg.content.strip_prefix('!') {
            self.handle_command(&ctx, &msg, rest).await;
            return;
        }
        self.handle_word(&ctx, &msg).await;
    }
}

// ============================================================
// MAIN
// ============================================================
#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    let token = std::env::var("DISCORD_TOKEN")
        .expect("❌ Thiếu DISCORD_TOKEN! Tạo file .env với DISCORD_TOKEN=your_token_here");

    let http = reqwest::Client::builder()
        .user_agent("noitu-bot-rs/1.0")
        .timeout(Duration::from_secs(60))
        .build()
        .expect("không tạo được HTTP client");

    println!("{}", "=".repeat(60));
    println!("🔧 ĐANG KHỞI TẠO TỪ ĐIỂN NỐI TỪ (đọc cache, không chờ mạng)...");
    println!("{}", "=".repeat(60));

    // Đọc cache (nếu hợp lệ) để bot sẵn sàng ngay; tải mạng làm ở nền.
    let cached = read_cache();
    let need_refresh = cached.is_none() || !is_cache_fresh();
    let initial = match cached {
        Some(words) => {
            println!("📂 Đã nạp {} từ từ cache.", fmt_num(words.len() as i64));
            Dict::new(words)
        }
        None => {
            println!("📂 Chưa có cache hợp lệ — sẽ tải từ điển ở chế độ nền.");
            Dict::default()
        }
    };
    let dict = Arc::new(RwLock::new(initial));
    let refreshing = Arc::new(AtomicBool::new(false));

    if need_refresh {
        refreshing.store(true, Ordering::SeqCst);
        let (d, c, f) = (dict.clone(), http.clone(), refreshing.clone());
        tokio::spawn(async move {
            println!("🔄 [Nền] Bắt đầu tải từ điển đầy đủ...");
            match refresh_dictionary(&d, &c).await {
                Ok(n) => println!("🎉 [Nền] Từ điển sẵn sàng: {} từ!", fmt_num(n as i64)),
                Err(e) => eprintln!("⚠️  [Nền] Lỗi khi tải từ điển: {e}"),
            }
            f.store(false, Ordering::SeqCst);
        });
    }

    let handler = Handler {
        dict,
        games: AsyncMutex::new(HashMap::new()),
        http,
        refreshing,
    };

    let intents = GatewayIntents::GUILDS
        | GatewayIntents::GUILD_MESSAGES
        | GatewayIntents::MESSAGE_CONTENT;

    let mut client = Client::builder(&token, intents)
        .event_handler(handler)
        .await
        .expect("không tạo được Discord client");

    if let Err(e) = client.start().await {
        eprintln!("❌ Lỗi client: {e}");
    }
}
