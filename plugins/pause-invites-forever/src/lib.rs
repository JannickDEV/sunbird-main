use std::{
   cell::RefCell,
   collections::HashSet,
};

use sunbird::plugin::{
   discord::get,
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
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
   ui::{
      Action,
      Choice,
      MenuAction,
      MenuTarget,
      add_menu_action,
      toast,
   },
};
use sunbird_sdk::Event;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Tag)]
enum Hook {
   Pause,
   Resume,
   Guild,
}

const FEATURE: &str = "INVITES_DISABLED";

#[derive(Default)]
struct State {
   /// Servers whose invites are paused, as their last create or update said.
   paused: HashSet<u64>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
   static HELD: RefCell<Option<(Vec<Subscription>, Vec<Action>)>> = const { RefCell::new(None) };
}

/// A guild's features, which newer gateway payloads nest under `properties`.
fn features(guild: &Value) -> Option<Vec<String>> {
   let list = guild
      .get("features")
      .or_else(|| guild.get("properties")?.get("features"))?;
   Some(list.items().iter().filter_map(Value::text).collect())
}

fn remember(guild: &Value) {
   let Some(id) = guild.get("id").and_then(|id| id.unsigned()) else {
      return;
   };
   let Some(features) = features(guild) else {
      return;
   };
   STATE.with_borrow_mut(|state| {
      if features.iter().any(|feature| feature == FEATURE) {
         state.paused.insert(id);
      } else {
         state.paused.remove(&id);
      }
   });
}

async fn set_paused(guild: u64, pause: bool) -> Result<(), String> {
   let path = format!("/guilds/{guild}");
   let response = get(path.clone()).await.map_err(|err| format!("{err:?}"))?;
   if response.status != 200 {
      return Err(format!("Discord returned HTTP {}", response.status));
   }
   let mut features = Value::parse(&response.body)
      .as_ref()
      .and_then(features)
      .ok_or_else(|| "Discord sent a server this plugin can't read".to_owned())?;
   features.retain(|feature| feature != FEATURE);
   if pause {
      features.push(FEATURE.to_owned());
   }
   let response = send(Write {
      method: WriteMethod::Patch,
      path,
      body: Some(format!(
         "{{\"features\":{}}}",
         features.as_slice().to_json()
      )),
   })
   .await
   .map_err(|err| format!("{err:?}"))?;
   match response.status {
      200..300 => Ok(()),
      403 => Err("you need the Manage Server permission".to_owned()),
      status => Err(format!("Discord returned HTTP {status}")),
   }
}

struct PauseInvitesForever;

#[sunbird_sdk::plugin(
   tags: Hook,
   grants: [gateway, discord_write],
   description: "Pauses a server's invites until you resume them, from the menu on the server (Desktop)",
   version: "1.0.0",
   author: "Dolfies, amia, JannickDEV",
   platform: "desktop",
)]
impl Plugin for PauseInvitesForever {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let mut held = Vec::new();
      for event in [Event::GuildCreate.name(), "GUILD_UPDATE"] {
         match subscribe(Hook::Guild.into(), event, all) {
            Ok(subscription) => held.push(subscription),
            Err(err) => write(Level::Warn, &format!("{event} is not tracked: {err:?}")),
         }
      }
      let row = |label: &str| {
         MenuAction {
            row:         Choice {
               label:  label.to_owned(),
               icon:   None,
               danger: false,
            },
            priority:    0,
            conditional: true,
            children:    Vec::new(),
         }
      };
      let rows = vec![
         add_menu_action(
            Hook::Pause.into(),
            MenuTarget::Guild,
            &row("Pause Invites Forever"),
         )
         .map_err(|err| err.name())?,
         add_menu_action(
            Hook::Resume.into(),
            MenuTarget::Guild,
            &row("Resume Invites"),
         )
         .map_err(|err| err.name())?,
      ];
      HELD.set(Some((held, rows)));
      Ok(())
   }

   async fn gateway_event(_tag: Hook, payload: &Payload) {
      remember(&payload.json());
   }

   fn menu_action_visible(tag: Hook, _target: MenuTarget, id: u64) -> bool {
      let paused = STATE.with_borrow(|state| state.paused.contains(&id));
      (tag == Hook::Resume) == paused
   }

   async fn menu_action(tag: Hook, _child: Option<u32>, _target: MenuTarget, id: u64) {
      let pause = tag == Hook::Pause;
      match set_paused(id, pause).await {
         Ok(()) => {
            STATE.with_borrow_mut(|state| {
               if pause {
                  state.paused.insert(id);
               } else {
                  state.paused.remove(&id);
               }
            });
            toast(if pause {
               "Invites paused until you resume them"
            } else {
               "Invites resumed"
            });
         },
         Err(reason) => toast(&format!("Couldn't change invites: {reason}")),
      }
   }
}
