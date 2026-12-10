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
   json::Value,
   types::Place,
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

fn describe(invite: &Value) -> Option<String> {
   let code = invite.get("code")?.text()?;
   let number = |key: &str| {
      invite
         .get(key)
         .and_then(|value| value.integer())
         .unwrap_or(0)
   };
   let expires = invite
      .get("expires_at")
      .and_then(|at| at.text())
      .and_then(|at| unix(&at))
      .map_or_else(|| "never".to_owned(), |at| format!("<t:{at}:R>"));
   Some(format!(
      "discord.gg/{code} · Expires {expires} · Used {} of {}",
      number("uses"),
      number("max_uses")
   ))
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
   Value::parse(&response.body)
      .as_ref()
      .and_then(describe)
      .ok_or_else(|| "Discord sent an invite this plugin can't read".to_owned())
}

async fn list() -> Result<String, String> {
   let response = get(PATH.to_owned())
      .await
      .map_err(|err| format!("{err:?}"))?;
   if response.status != 200 {
      return Err(format!("Discord returned HTTP {}", response.status));
   }
   let lines: Vec<String> = Value::parse(&response.body)
      .map_or_default(|list| list.items())
      .iter()
      .filter_map(describe)
      .collect();
   Ok(if lines.is_empty() {
      "You have no active friend invites.".to_owned()
   } else {
      lines.join("\n")
   })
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
         leaf("create", "Creates a friend invite link"),
         leaf("list", "Lists your active friend invites"),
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
         Some("list") => list().await,
         Some("revoke") => revoke().await,
         _ => Err("Pick create, list or revoke".to_owned()),
      };
      Outcome::Reply(result.unwrap_or_else(|err| format!("Couldn't do that: {err}")))
   }
}
