use std::cell::RefCell;

use exports::sunbird::plugin::{
   discord_write_handler::RequestVerdict,
   messages_handler::Verdict,
};
use sunbird::plugin::{
   discord::{
      Interceptor,
      Method,
      Request,
      Route,
   },
   discord_write::intercept_requests,
   entities::Body,
   messages::{
      SendHook,
      hook_send,
   },
   types::Place,
   ui::toast,
};
use sunbird_sdk::Api;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "sanitizeEdits",
      title = "Sanitize edits",
      description = "Also remove invisible characters from messages you edit",
      default = true
   )]
   sanitize_edits: bool,
   #[setting(
      key = "showToast",
      title = "Show a toast",
      description = "Say so when invisible characters were removed",
      default = true
   )]
   show_toast:     bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Send,
   Edit,
}

struct Hooks {
   _send: SendHook,
   _edit: Interceptor,
}

thread_local! {
   static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
}

/// Zero width spaces and joiners, direction marks and overrides, invisible
/// operators, the byte order mark and soft hyphens, which can hide a
/// per-recipient fingerprint in text that looks the same.
const fn invisible(c: char) -> bool {
   matches!(
      c,
      '\u{200B}'..='\u{200F}'
         | '\u{202A}'..='\u{202E}'
         | '\u{2060}'..='\u{2064}'
         | '\u{206A}'..='\u{206F}'
         | '\u{FEFF}'
         | '\u{00AD}'
   )
}

fn emoji(c: char) -> bool {
   c >= '\u{1F000}' || ('\u{2190}'..='\u{2BFF}').contains(&c) || c == '\u{FE0F}'
}

/// A joiner inside an emoji sequence (U+200D) or a non-joiner between letters
/// of a script that needs it (U+200C) is part of the text, not a mark.
fn needed(c: char, before: Option<char>, after: Option<char>) -> bool {
   let (Some(before), Some(after)) = (before, after) else {
      return false;
   };
   match c {
      '\u{200D}' => emoji(before) && emoji(after),
      '\u{200C}' => {
         let letter = |c: char| c.is_alphabetic() && !c.is_ascii();
         letter(before) && letter(after)
      },
      _ => false,
   }
}

/// `text` without invisible characters, or None when it had none.
fn sanitize(text: &str) -> Option<String> {
   let chars: Vec<char> = text.chars().collect();
   let mut clean = String::with_capacity(text.len());
   let mut removed = false;
   for (at, &c) in chars.iter().enumerate() {
      let before = at.checked_sub(1).map(|at| chars[at]);
      if invisible(c) && !needed(c, before, chars.get(at + 1).copied()) {
         removed = true;
      } else {
         clean.push(c);
      }
   }
   removed.then(|| {
      if Options::load().show_toast {
         toast("Removed invisible characters from your message");
      }
      clean
   })
}

struct ZeroWidthSanitizer;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [discord_write, messages],
   description: "Removes invisible zero width characters from messages you send, so they can't carry a fingerprint",
   version: "1.0.0",
   author: "irritably, JannickDEV",
)]
impl Plugin for ZeroWidthSanitizer {
   async fn init() -> Result<(), String> {
      HOOKS.set(Some(Hooks {
         _send: hook_send(Hook::Send.into()),
         _edit: intercept_requests(Hook::Edit.into(), &Route {
            method:   Some(Method::Patch),
            endpoint: Api::Message.into(),
         }),
      }));
      Ok(())
   }

   fn send(_tag: Hook, text: String, _place: Place) -> Verdict {
      sanitize(&text).map_or(Verdict::Keep, Verdict::Replace)
   }

   fn discord_request(_tag: Hook, _request: Request, body: &Body) -> RequestVerdict {
      if Options::load().sanitize_edits {
         for message in body.messages() {
            if let Some(clean) = message.content().as_deref().and_then(sanitize) {
               let _ = message.set_content(&clean);
            }
         }
      }
      RequestVerdict::Keep
   }
}
