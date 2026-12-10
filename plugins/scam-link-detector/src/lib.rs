use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
      VecDeque,
   },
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
   host::{
      current_user,
      defer,
      now,
   },
   http::{
      Method as HttpMethod,
      Request as HttpRequest,
      fetch,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   storage,
   stores::{
      Cell,
      sql,
   },
   ui::{
      Decorator,
      Piece,
      Rendered,
      decorate,
      notify,
   },
};
use sunbird_sdk::{
   Api,
   Decoration,
   Event,
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "notify",
      title = "Notify",
      description = "Show a notification when a new message has a scam link",
      default = true
   )]
   notify: bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Line,
   Created,
   Updated,
   History,
   Refresh,
}

/// Messages whose verdict is kept, the oldest dropped first.
const KEPT: usize = 4096;
/// Messages read from the cache in one query.
const BATCH: usize = 100;
const RED: u32 = 0xFFF2_3F43;
const LIST_URL: &str =
   "https://raw.githubusercontent.com/Discord-AntiScam/scam-links/main/list.txt";
/// How old the saved list may get before it is fetched again.
const STALE_MS: u64 = 12 * 60 * 60 * 1000;
/// How long to wait after a failed fetch.
const RETRY_MS: u64 = 15 * 60 * 1000;
const SAVED_LIST: &str = "list";
const SAVED_AT: &str = "fetchedAt";

#[derive(Default)]
struct State {
   domains:  HashSet<String>,
   fetched:  u64,
   fetching: bool,
   /// What each checked message shows, None when it has no known scam link.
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

/// Characters around a link in a message that are not part of it.
fn boundary(c: char) -> bool {
   c.is_whitespace() || "<>()[]{}\"'`|*~,;!".contains(c)
}

/// The hosts linked in `text`, with or without `http(s)://`, lowercase and
/// without `www.`.
fn hosts(text: &str) -> Vec<String> {
   let mut hosts = Vec::new();
   for token in text.split(boundary) {
      let token = token.to_lowercase();
      let (rest, scheme) = match token.split_once("://") {
         Some(("http" | "https", rest)) => (rest, true),
         Some(_) => continue,
         None => (token.as_str(), false),
      };
      let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
      let host = authority.rsplit('@').next().unwrap_or_default();
      let host = host.split(':').next().unwrap_or_default().trim_matches('.');
      let host = host.strip_prefix("www.").unwrap_or(host);
      let domain_like = host.contains('.')
         && host
            .chars()
            .all(|c| c.is_alphanumeric() || c == '.' || c == '-')
         && host
            .rsplit('.')
            .next()
            .is_some_and(|tld| tld.len() >= 2 && !tld.chars().all(|c| c.is_ascii_digit()));
      if domain_like && (scheme || !authority.contains('@')) {
         hosts.push(host.to_owned());
      }
   }
   hosts
}

/// Known scam domains linked in `text`, matching a listed domain or any
/// subdomain of one.
fn scams(text: &str, domains: &HashSet<String>) -> Vec<String> {
   let mut found = Vec::new();
   for host in hosts(text) {
      let mut name = host.as_str();
      loop {
         if domains.contains(name) {
            if !found.contains(&host) {
               found.push(host.clone());
            }
            break;
         }
         let Some((_, parent)) = name.split_once('.') else {
            break;
         };
         if !parent.contains('.') {
            break;
         }
         name = parent;
      }
   }
   found
}

fn content(message: &Value) -> String {
   let mut text = message
      .get("content")
      .and_then(|content| content.text())
      .unwrap_or_default();
   for embed in message.get("embeds").map_or_default(|list| list.items()) {
      if let Some(url) = embed.get("url").and_then(|url| url.text()) {
         text.push('\n');
         text.push_str(&url);
      }
   }
   for snapshot in message
      .get("message_snapshots")
      .map_or_default(|list| list.items())
   {
      if let Some(forwarded) = snapshot.get("message") {
         text.push('\n');
         text.push_str(&content(&forwarded));
      }
   }
   text
}

/// Checks `message`, as Discord's JSON, and redraws it when it has a scam
/// link. `live` notifies about a new message from someone else.
fn check(message: &Value, live: bool) {
   let Some(id) = message.get("id").and_then(|id| id.unsigned()) else {
      return;
   };
   let found = STATE.with_borrow(|state| {
      (!state.domains.is_empty()).then(|| scams(&content(message), &state.domains))
   });
   let Some(found) = found else {
      return;
   };
   let verdict = (!found.is_empty()).then(|| {
      format!(
         "Known scam link: {}. Don't open it or sign in through it.",
         found.join(", ")
      )
   });
   let author = message
      .get("author")
      .and_then(|author| author.get("id")?.unsigned());
   if live && verdict.is_some() && author != current_user() && Options::load().notify {
      notify(
         "Scam link",
         Some(&format!("A new message links to {}", found.join(", "))),
         false,
      );
   }
   STATE.with_borrow_mut(|state| {
      let redraw = verdict.is_some();
      state.record(id, verdict);
      if redraw && let Some(line) = &state.line {
         line.invalidate(Some(id));
      }
   });
}

fn load(list: &str, fetched: u64) {
   let domains: HashSet<String> = list
      .lines()
      .map(|line| line.trim().to_lowercase())
      .filter(|line| !line.is_empty() && !line.starts_with('#'))
      .collect();
   if domains.is_empty() {
      return;
   }
   STATE.with_borrow_mut(|state| {
      state.domains = domains;
      state.fetched = fetched;
      state.verdicts.clear();
      state.order.clear();
      if let Some(line) = &state.line {
         line.invalidate(None);
      }
   });
}

fn load_saved() {
   let list = storage::get(SAVED_LIST).and_then(|json| Value::parse(&json)?.text());
   let at = storage::get(SAVED_AT).and_then(|json| json.parse().ok());
   if let (Some(list), Some(at)) = (list, at) {
      load(&list, at);
   }
}

/// Fetches the list when the one in hand is stale, keeping it for later starts.
async fn refresh() {
   let stale = STATE.with_borrow_mut(|state| {
      let stale = !state.fetching && now().saturating_sub(state.fetched) > STALE_MS;
      state.fetching |= stale;
      stale
   });
   if !stale {
      return;
   }
   let request = HttpRequest {
      method:  HttpMethod::Get,
      url:     LIST_URL.to_owned(),
      headers: Vec::new(),
      body:    None,
   };
   match fetch(request).await {
      Ok(response) if response.status == 200 => {
         let list = String::from_utf8_lossy(&response.body).into_owned();
         let at = now();
         load(&list, at);
         let _ = storage::set(SAVED_LIST, &list.to_json());
         let _ = storage::set(SAVED_AT, &at.to_string());
      },
      failed => {
         match failed {
            Ok(response) => {
               write(
                  Level::Warn,
                  &format!("fetching the scam list: HTTP {}", response.status),
               )
            },
            Err(err) => write(Level::Warn, &format!("fetching the scam list: {err:?}")),
         }
         STATE.with_borrow_mut(|state| state.fetched = now().saturating_sub(STALE_MS - RETRY_MS));
      },
   }
   STATE.with_borrow_mut(|state| state.fetching = false);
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
               check(&message, false);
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

struct ScamLinkDetector;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [gateway, discord_read, http],
   description: "Warns under messages that link to known scam sites, from the Discord AntiScam list",
   version: "1.0.0",
   author: "irritably, JannickDEV",
   warning: "Downloads the Discord AntiScam domain list from GitHub (raw.githubusercontent.com)",
)]
impl Plugin for ScamLinkDetector {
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
      load_saved();
      defer(Hook::Refresh.into(), 0);
      Ok(())
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      if let Some(message) = payload.message() {
         check(&message.json(), matches!(tag, Hook::Created));
      }
      refresh().await;
   }

   async fn discord_response(_tag: Hook, _request: Request, status: u16, body: &Body) {
      if (200..300).contains(&status) {
         for message in body.messages() {
            check(&message.json(), false);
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
               color: Some(RED),
               icons: Vec::new(),
            }],
            tint:   None,
         })
      })
   }

   async fn deferred(tag: Hook, _id: u64) {
      match tag {
         Hook::Refresh => refresh().await,
         _ => read_pending().await,
      }
   }
}
