use std::{
   cell::RefCell,
   collections::HashMap,
};

use exports::sunbird::plugin::discord_write_handler::RequestVerdict;
use sunbird::plugin::{
   discord::{
      Endpoint,
      Interceptor,
      Method,
      Pattern,
      Request,
      Route,
   },
   discord_write::intercept_requests,
   entities::Body,
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   json::Value,
   log::{
      Level,
      write,
   },
   stores::{
      Cell,
      sql,
   },
   ui::toast,
};
use sunbird_sdk::Event;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "silenceGroupCalls",
      title = "Silence group calls",
      description = "Don't ring the members of a group DM when you start a call in it",
      default = true
   )]
   groups: bool,
   #[setting(
      key = "silenceDmCalls",
      title = "Silence DM calls",
      description = "Don't ring the other person when you start a call in a DM",
      default = false
   )]
   dms:    bool,
   #[setting(
      key = "showToast",
      title = "Show a toast",
      description = "Say so when a ring was skipped",
      default = true
   )]
   toast:  bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Ring,
   Ready,
   ChannelCreate,
}

/// Discord's channel types for a DM and a group DM.
const DM: i64 = 1;
const GROUP_DM: i64 = 3;

#[derive(Default)]
struct State {
   /// Private channels by id, with their type.
   kinds: HashMap<u64, i64>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
   static HELD: RefCell<Option<(Interceptor, Vec<Subscription>)>> = const { RefCell::new(None) };
}

fn remember(channel: &Value) {
   let fields = channel.fields(&["id".to_owned(), "type".to_owned()]);
   if let [Some(id), Some(kind)] = fields.as_slice()
      && let (Some(id), Some(kind)) = (id.unsigned(), kind.integer())
      && matches!(kind, DM | GROUP_DM)
   {
      STATE.with_borrow_mut(|state| state.kinds.insert(id, kind));
   }
}

fn text(cell: Option<&Cell>) -> Option<String> {
   match cell? {
      Cell::Text(text) => Some(text.clone()),
      Cell::Blob(bytes) => String::from_utf8(bytes.clone()).ok(),
      Cell::Integer(number) => Some(number.to_string()),
      _ => None,
   }
}

/// Private channels already in the client's cache, keyed `guild:channel` with
/// each id zero-padded to 20 digits.
async fn read_cache() {
   let query = "SELECT k, json_extract(CAST(v AS TEXT), '$.type') AS t FROM channels WHERE \
                json_extract(CAST(v AS TEXT), '$.type') IN (1, 3)";
   let rows = match sql(query.to_owned(), Vec::new()).await {
      Ok(rows) => rows,
      Err(err) => {
         write(Level::Warn, &format!("reading the channel cache: {err}"));
         return;
      },
   };
   STATE.with_borrow_mut(|state| {
      for row in &rows.rows {
         let id = text(row.first()).and_then(|key| key.rsplit(':').next()?.parse().ok());
         let kind = text(row.get(1)).and_then(|kind| kind.parse().ok());
         if let (Some(id), Some(kind)) = (id, kind) {
            state.kinds.insert(id, kind);
         }
      }
   });
}

/// The channel in `/channels/{id}/call/ring`.
fn channel(path: &str) -> Option<u64> {
   path
      .strip_prefix("/channels/")?
      .split('/')
      .next()?
      .parse()
      .ok()
}

/// A ring naming people, like Ring to Call on one member, is always meant.
fn targeted(body: &Body) -> bool {
   body
      .json()
      .and_then(|json| json.get("recipients"))
      .is_some_and(|recipients| !recipients.items().is_empty())
}

struct SilentCall;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [gateway, discord_write],
   description: "Starts DM and group calls without ringing everyone, while rings you aim at someone still go through",
   version: "1.0.0",
   author: "gandhistyle, JannickDEV",
)]
impl Plugin for SilentCall {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut subscriptions = vec![subscribe(
         Hook::ChannelCreate.into(),
         Event::ChannelCreate.name(),
         all,
      )?];
      // Phones never pass READY through the gateway, and the cache read below
      // covers it there.
      subscriptions.extend(subscribe(Hook::Ready.into(), Event::Ready.name(), all).ok());
      let ring = intercept_requests(Hook::Ring.into(), &Route {
         method:   Some(Method::Post),
         endpoint: Endpoint::Path(Pattern {
            prefix: "/channels/".to_owned(),
            suffix: Some("/call/ring".to_owned()),
         }),
      });
      HELD.set(Some((ring, subscriptions)));
      read_cache().await;
      Ok(())
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      match tag {
         Hook::Ready => {
            if let Some(list) = json.get("private_channels") {
               list.items().iter().for_each(remember);
            }
         },
         Hook::ChannelCreate => remember(&json),
         Hook::Ring => {},
      }
   }

   fn discord_request(_tag: Hook, request: Request, body: &Body) -> RequestVerdict {
      if targeted(body) {
         return RequestVerdict::Keep;
      }
      let Some(id) = channel(&request.path) else {
         return RequestVerdict::Keep;
      };
      let options = Options::load();
      let silence = match STATE.with_borrow(|state| state.kinds.get(&id).copied()) {
         Some(GROUP_DM) => options.groups,
         Some(DM) => options.dms,
         _ => false,
      };
      if !silence {
         return RequestVerdict::Keep;
      }
      if options.toast {
         toast("Started the call without ringing anyone");
      }
      RequestVerdict::Drop
   }
}
