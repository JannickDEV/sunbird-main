use std::cell::RefCell;

use sunbird::plugin::{
   commands::{
      Branch,
      Command,
      CommandShape,
      Invocation,
      Outcome,
      Subcommand,
      declare_command,
   },
   discord::get,
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   host::{
      defer,
      now,
   },
   json::Value,
   types::Place,
   ui::{
      Choice,
      choose,
      copy,
      toast,
   },
};

thread_local! {
   static COMMAND: RefCell<Option<Command>> = const { RefCell::new(None) };
}

const PATH: &str = "/users/@me/invites";

/// Days from 1970-01-01 to a date in the proleptic Gregorian calendar.
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
   let year = if month <= 2 { year - 1 } else { year };
   let era = year.div_euclid(400);
   let of_era = year - era * 400;
   let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
   let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
   era * 146_097 + of_cycle - 719_468
}

/// Unix seconds of a timestamp like `2026-12-17T14:50:00.123+00:00`, which is
/// how Discord sends `expires_at` (always in UTC).
fn unix(iso: &str) -> Option<i64> {
   let number = |range: std::ops::Range<usize>| iso.get(range)?.parse::<i64>().ok();
   let days = days_from_civil(number(0..4)?, number(5..7)?, number(8..10)?);
   Some(days * 86_400 + number(11..13)? * 3600 + number(14..16)? * 60 + number(17..19)?)
}

/// How far off `at` is from `now`, both in unix seconds, like `in 7 days`.
fn until(at: i64, now: i64) -> String {
   let minutes = (at - now + 30).div_euclid(60);
   let (count, unit) = match minutes {
      ..1 => return "now".to_owned(),
      1..60 => (minutes, "minute"),
      60..1440 => ((minutes + 30) / 60, "hour"),
      _ => ((minutes + 720) / 1440, "day"),
   };
   format!("in {count} {unit}{}", if count == 1 { "" } else { "s" })
}

struct Invite {
   code:     String,
   /// Unix seconds, or none for an invite that never expires.
   expires:  Option<i64>,
   uses:     i64,
   max_uses: i64,
}

impl Invite {
   fn read(invite: &Value) -> Option<Self> {
      let number = |key: &str| {
         invite
            .get(key)
            .and_then(|value| value.integer())
            .unwrap_or(0)
      };
      Some(Self {
         code:     invite.get("code")?.text()?,
         expires:  invite
            .get("expires_at")
            .and_then(|at| at.text())
            .and_then(|at| unix(&at)),
         uses:     number("uses"),
         max_uses: number("max_uses"),
      })
   }

   fn describe(&self) -> String {
      let seconds = i64::try_from(now() / 1000).unwrap_or(i64::MAX);
      let expires = self
         .expires
         .map_or_else(|| "never".to_owned(), |at| until(at, seconds));
      format!(
         "discord.gg/{} · Expires {expires} · Used {} of {}",
         self.code, self.uses, self.max_uses
      )
   }

   fn copy(&self) {
      copy(&format!("https://discord.gg/{}", self.code));
   }
}

async fn create() -> Result<String, String> {
   let response = send(Write {
      method: WriteMethod::Post,
      path:   PATH.to_owned(),
      body:   Some("{}".to_owned()),
   })
   .await
   .map_err(|err| format!("{err:?}"))?;
   if !(200..300).contains(&response.status) {
      return Err(format!("Discord returned HTTP {}", response.status));
   }
   let invite = Value::parse(&response.body)
      .as_ref()
      .and_then(Invite::read)
      .ok_or_else(|| "Discord sent an invite this plugin can't read".to_owned())?;
   invite.copy();
   Ok(format!("Copied {}", invite.describe()))
}

/// Lists the invites until the user picks one to copy or closes the list.
async fn list() -> Result<(), String> {
   let response = get(PATH.to_owned())
      .await
      .map_err(|err| format!("{err:?}"))?;
   if response.status != 200 {
      return Err(format!("Discord returned HTTP {}", response.status));
   }
   let invites: Vec<Invite> = Value::parse(&response.body)
      .map_or_default(|list| list.items())
      .iter()
      .filter_map(Invite::read)
      .collect();
   if invites.is_empty() {
      toast("You have no active friend invites.");
      return Ok(());
   }
   let rows = invites
      .iter()
      .map(|invite| {
         Choice {
            label:  invite.describe(),
            icon:   None,
            danger: false,
         }
      })
      .collect();
   let picked = choose(Some("Pick a friend invite to copy".to_owned()), None, rows).await;
   if let Some(invite) = picked.and_then(|row| invites.get(usize::try_from(row).ok()?)) {
      invite.copy();
      toast(&format!("Copied discord.gg/{}", invite.code));
   }
   Ok(())
}

async fn revoke() -> Result<String, String> {
   let response = send(Write {
      method: WriteMethod::Delete,
      path:   PATH.to_owned(),
      body:   None,
   })
   .await
   .map_err(|err| format!("{err:?}"))?;
   if (200..300).contains(&response.status) {
      Ok("Revoked all your friend invites.".to_owned())
   } else {
      Err(format!("Discord returned HTTP {}", response.status))
   }
}

fn failed(err: &str) -> String {
   format!("Couldn't do that: {err}")
}

fn leaf(name: &str, description: &str) -> Branch {
   Branch::Subcommand(Subcommand {
      name:        name.to_owned(),
      description: description.to_owned(),
      options:     Vec::new(),
   })
}

struct FriendInvites;

#[sunbird_sdk::plugin(
   grants: [discord_write],
   description: "Creates, lists and revokes friend invite links with /friend-invites",
   version: "1.0.0",
   author: "afn, Dziurwa, JannickDEV",
)]
impl Plugin for FriendInvites {
   async fn init() -> Result<(), String> {
      let shape = CommandShape::Subcommands(vec![
         leaf("create", "Creates a friend invite link and copies it"),
         leaf("list", "Lists your active friend invites, to copy one"),
         leaf("revoke", "Revokes all your friend invites"),
      ]);
      let command = declare_command(
         0,
         "friend-invites",
         "Manages your friend invite links",
         None,
         &shape,
      )
      .map_err(|err| format!("{err:?}"))?;
      COMMAND.set(Some(command));
      Ok(())
   }

   async fn invoked(_tag: u32, invocation: Invocation, _place: Place) -> Outcome {
      let result = match invocation.path.first().map(String::as_str) {
         Some("create") => create().await,
         // The host drops a command's reply after 10 seconds, and the list
         // waits for the user.
         Some("list") => {
            defer(0, 0);
            return Outcome::None;
         },
         Some("revoke") => revoke().await,
         _ => Err("Pick create, list or revoke".to_owned()),
      };
      Outcome::Reply(result.unwrap_or_else(|err| failed(&err)))
   }

   async fn deferred(_tag: u32, _id: u64) {
      if let Err(err) = list().await {
         toast(&failed(&err));
      }
   }
}
