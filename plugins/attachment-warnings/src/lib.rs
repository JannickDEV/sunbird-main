use std::{
   cell::RefCell,
   collections::{
      HashMap,
      VecDeque,
   },
   fmt::Write as _,
};

use sunbird::plugin::{
   discord::{
      Interceptor,
      Method,
      Request,
      Route,
      observe,
   },
   entities::Body,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::defer,
   json::Value,
   log::{
      Level,
      write,
   },
   stores::{
      Cell,
      sql,
   },
   ui::{
      Decorator,
      Piece,
      Rendered,
      decorate,
   },
};
use sunbird_sdk::{
   Api,
   Decoration,
   Event,
};

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Line,
   Created,
   Updated,
   History,
}

/// Messages whose verdict is kept, the oldest dropped first.
const KEPT: usize = 4096;
/// Messages read from the cache in one query.
const BATCH: usize = 100;
const YELLOW: u32 = 0xFFF0_B232;

const EXECUTABLE: &[&str] = &[
   "exe", "scr", "com", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "msi",
   "msp", "lnk", "url", "reg", "dll", "cpl", "jar", "app", "apk", "dmg", "pkg", "sh", "desktop",
   "appimage",
];
/// What an executable's name pretends to be in `invoice.pdf.exe`.
const DISGUISE: &[&str] = &[
   "pdf", "txt", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "jpg", "jpeg", "png", "gif", "webp",
   "mp3", "mp4", "wav", "zip", "rar",
];
const MACROS: &[&str] = &["docm", "xlsm", "pptm", "xlam", "dotm"];

#[derive(Default)]
struct State {
   /// What each checked message shows, None when its files look fine.
   verdicts: HashMap<u64, Option<String>>,
   order:    VecDeque<u64>,
   /// Messages drawn before anything told the plugin about them.
   pending:  Vec<u64>,
   line:     Option<Decorator>,
}

impl State {
   fn record(&mut self, id: u64, verdict: Option<String>) {
      if self.verdicts.insert(id, verdict).is_none() {
         self.order.push_back(id);
      }
      while self.order.len() > KEPT {
         if let Some(old) = self.order.pop_front() {
            self.verdicts.remove(&old);
         }
      }
   }
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
   static HELD: RefCell<Option<(Vec<Subscription>, Vec<Interceptor>)>> = const { RefCell::new(None) };
}

/// Unicode's format characters (Cf) that can hide in a name: direction
/// overrides like U+202E turn `exe.pdf` around on screen.
const fn format_char(c: char) -> bool {
   matches!(
      c,
      '\u{00AD}'
         | '\u{0600}'..='\u{0605}'
         | '\u{061C}'
         | '\u{06DD}'
         | '\u{070F}'
         | '\u{180E}'
         | '\u{200B}'..='\u{200F}'
         | '\u{202A}'..='\u{202E}'
         | '\u{2060}'..='\u{2064}'
         | '\u{2066}'..='\u{206F}'
         | '\u{FEFF}'
         | '\u{FFF9}'..='\u{FFFB}'
         | '\u{E0001}'
         | '\u{E0020}'..='\u{E007F}'
   )
}

const fn hidden(c: char) -> bool {
   c.is_control() || format_char(c)
}

/// Why `filename` deserves a second look, from its name alone.
fn reasons(filename: &str) -> Vec<&'static str> {
   let mut reasons = Vec::new();
   if filename.contains(hidden) {
      reasons.push("has invisible or direction changing characters");
   }
   let visible = filename.replace(hidden, "");
   let name = visible
      .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
      .to_lowercase();
   let mut parts = name.rsplit('.');
   let extension = parts.next().unwrap_or_default();
   let before = parts.next().map(str::trim_end);
   let has_dot = name.contains('.');
   if has_dot && EXECUTABLE.contains(&extension) {
      reasons.push("is a program, installer, script or shortcut");
      if before.is_some_and(|before| DISGUISE.contains(&before)) {
         reasons.push("has a double extension to look like a document or media file");
      }
   }
   if has_dot && MACROS.contains(&extension) {
      reasons.push("is a document format that can run macros");
   }
   if filename.ends_with(|c: char| c == '.' || c.is_whitespace()) {
      reasons.push("ends in spaces or dots that can hide its type");
   }
   if filename.contains(['/', '\\']) {
      reasons.push("contains path separators");
   }
   reasons
}

/// The filename as it can be read safely, with each hidden character named.
fn shown(filename: &str) -> String {
   let mut out = String::new();
   for c in filename.chars() {
      if hidden(c) {
         let _ = write!(out, "[U+{:04X}]", u32::from(c));
      } else {
         out.push(c);
      }
   }
   if out.chars().count() > 120 {
      let head: String = out.chars().take(80).collect();
      let tail: String = out
         .chars()
         .rev()
         .take(30)
         .collect::<Vec<_>>()
         .into_iter()
         .rev()
         .collect();
      out = format!("{head}...{tail}");
   }
   out
}

fn attachments(message: &Value) -> Vec<String> {
   let mut names: Vec<String> = message
      .get("attachments")
      .map_or_default(|list| list.items())
      .iter()
      .filter_map(|attachment| attachment.get("filename")?.text())
      .collect();
   for snapshot in message
      .get("message_snapshots")
      .map_or_default(|list| list.items())
   {
      if let Some(forwarded) = snapshot.get("message") {
         names.extend(attachments(&forwarded));
      }
   }
   names
}

/// What to show under `message`, a message as Discord's JSON.
fn verdict(message: &Value) -> Option<String> {
   let lines: Vec<String> = attachments(message)
      .iter()
      .filter_map(|name| {
         let reasons = reasons(name);
         (!reasons.is_empty()).then(|| format!("{} {}", shown(name), reasons.join(", ")))
      })
      .collect();
   (!lines.is_empty()).then(|| {
      format!(
         "Check before opening (judged by name only): {}",
         lines.join("; ")
      )
   })
}

fn check(message: &Value) {
   let Some(id) = message.get("id").and_then(|id| id.unsigned()) else {
      return;
   };
   let verdict = verdict(message);
   STATE.with_borrow_mut(|state| {
      let redraw = verdict.is_some();
      state.record(id, verdict);
      if redraw && let Some(line) = &state.line {
         line.invalidate(Some(id));
      }
   });
}

fn text(cell: &Cell) -> Option<String> {
   match cell {
      Cell::Text(text) => Some(text.clone()),
      Cell::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
      _ => None,
   }
}

/// Checks the messages drawn so far from the client's cache, whose keys end
/// in the message id zero-padded to 20 digits.
async fn read_pending() {
   let ids: Vec<u64> = STATE.with_borrow_mut(|state| {
      let take = state.pending.len().min(BATCH);
      state.pending.drain(..take).collect()
   });
   if ids.is_empty() {
      return;
   }
   let marks = vec!["?"; ids.len()].join(",");
   let query = format!("SELECT CAST(v AS TEXT) FROM messages WHERE substr(k, -20) IN ({marks})");
   let args = ids.iter().map(|id| format!("{id:020}")).collect();
   match sql(query, args).await {
      Ok(rows) => {
         for row in rows.rows {
            if let Some(message) = row
               .first()
               .and_then(text)
               .and_then(|text| Value::parse(&text))
            {
               check(&message);
            }
         }
      },
      Err(err) => write(Level::Warn, &format!("reading cached messages: {err}")),
   }
   STATE.with_borrow_mut(|state| {
      for id in ids {
         if !state.verdicts.contains_key(&id) {
            state.record(id, None);
         }
      }
      if !state.pending.is_empty() {
         defer(Hook::Line.into(), 0);
      }
   });
}

struct AttachmentWarnings;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [gateway, discord_read],
   description: "Warns under messages with files whose names hide a program, a double extension or invisible characters",
   version: "1.0.0",
   author: "irritably, JannickDEV",
)]
impl Plugin for AttachmentWarnings {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let subscriptions = vec![
         subscribe(Hook::Created.into(), Event::MessageCreate.name(), all)?,
         subscribe(Hook::Updated.into(), Event::MessageUpdate.name(), all)?,
      ];
      let history = [Api::Messages, Api::Search, Api::Pins]
         .map(|api| {
            observe(Hook::History.into(), &Route {
               method:   Some(Method::Get),
               endpoint: api.into(),
            })
         })
         .into();
      let line = decorate(Hook::Line.into(), Decoration::MessageContent.name(), 0)?;
      STATE.with_borrow_mut(|state| state.line = Some(line));
      HELD.set(Some((subscriptions, history)));
      Ok(())
   }

   async fn gateway_event(_tag: Hook, payload: &Payload) {
      if let Some(message) = payload.message() {
         check(&message.json());
      }
   }

   async fn discord_response(_tag: Hook, _request: Request, status: u16, body: &Body) {
      if (200..300).contains(&status) {
         for message in body.messages() {
            check(&message.json());
         }
      }
   }

   fn render(_tag: Hook, id: u64) -> Option<Rendered> {
      STATE.with_borrow_mut(|state| {
         let Some(verdict) = state.verdicts.get(&id) else {
            if !state.pending.contains(&id) {
               state.pending.push(id);
               if state.pending.len() == 1 {
                  defer(Hook::Line.into(), 0);
               }
            }
            return None;
         };
         Some(Rendered {
            pieces: vec![Piece {
               text:  verdict.clone()?,
               color: Some(YELLOW),
               icons: Vec::new(),
            }],
            tint:   None,
         })
      })
   }

   async fn deferred(_tag: Hook, _id: u64) {
      read_pending().await;
   }
}
