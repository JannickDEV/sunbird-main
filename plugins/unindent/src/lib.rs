use std::cell::RefCell;

use exports::sunbird::plugin::{
   discord_write_handler::RequestVerdict,
   messages_handler::Verdict,
   rewrite_handler,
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
   gateway::{
      Filter,
      Payload,
      Subscription,
   },
   messages::{
      SendHook,
      hook_send,
   },
   rewrite::{
      intercept,
      set_content,
   },
   types::Place,
};
use sunbird_sdk::{
   Api,
   Event,
};

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "incoming",
      title = "Unindent received code blocks",
      description = "Also trim code blocks in messages from others as they arrive",
      default = true
   )]
   incoming: bool,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Send,
   Edit,
   Received,
}

struct Hooks {
   _send:     SendHook,
   _edit:     Interceptor,
   _received: [Subscription; 2],
}

thread_local! {
   static HOOKS: RefCell<Option<Hooks>> = const { RefCell::new(None) };
}

/// `code` with the indentation its lines share removed. Tabs count as four
/// spaces, since only bots can send them.
fn unindent(code: &str) -> String {
   let code = code.replace('\t', "    ");
   let shared = code
      .lines()
      .filter(|line| !line.trim().is_empty())
      .map(|line| line.len() - line.trim_start_matches(' ').len())
      .min()
      .unwrap_or(0);
   if shared == 0 {
      return code;
   }
   let pad = " ".repeat(shared);
   code
      .split('\n')
      .map(|line| {
         line
            .strip_prefix(pad.as_str())
            .unwrap_or_else(|| line.trim_start_matches(' '))
      })
      .collect::<Vec<_>>()
      .join("\n")
}

/// `text` with every multi-line code block unindented, or None when nothing
/// changed. A block's first line holds its language.
fn unindent_blocks(text: &str) -> Option<String> {
   if !text.contains("```") {
      return None;
   }
   let mut out = String::with_capacity(text.len());
   for (at, piece) in text.split("```").enumerate() {
      if at > 0 {
         out.push_str("```");
      }
      match piece.split_once('\n') {
         Some((language, body)) if at % 2 == 1 => {
            let (body, closing) = body
               .strip_suffix('\n')
               .map_or((body, ""), |body| (body, "\n"));
            out.push_str(language);
            out.push('\n');
            out.push_str(&unindent(body));
            out.push_str(closing);
         },
         _ => out.push_str(piece),
      }
   }
   (out != text).then_some(out)
}

struct Unindent;

#[sunbird_sdk::plugin(
   tags: Hook,
   settings: Options,
   grants: [rewrite, discord_write, messages],
   description: "Trims the indentation code blocks share, in what you send and what you receive",
   version: "1.0.0",
   author: "Ven, JannickDEV",
)]
impl Plugin for Unindent {
   async fn init() -> Result<(), String> {
      let all = || {
         Filter {
            channel: None,
            guild:   None,
            author:  None,
         }
      };
      HOOKS.set(Some(Hooks {
         _send:     hook_send(Hook::Send.into()),
         _edit:     intercept_requests(Hook::Edit.into(), &Route {
            method:   Some(Method::Patch),
            endpoint: Api::Message.into(),
         }),
         _received: [
            intercept(Hook::Received.into(), Event::MessageCreate.name(), all())?,
            intercept(Hook::Received.into(), Event::MessageUpdate.name(), all())?,
         ],
      }));
      Ok(())
   }

   fn send(_tag: Hook, text: String, _place: Place) -> Verdict {
      unindent_blocks(&text).map_or(Verdict::Keep, Verdict::Replace)
   }

   fn discord_request(_tag: Hook, _request: Request, body: &Body) -> RequestVerdict {
      for message in body.messages() {
         if let Some(text) = message.content().as_deref().and_then(unindent_blocks) {
            let _ = message.set_content(&text);
         }
      }
      RequestVerdict::Keep
   }

   fn rewrite(_tag: Hook, payload: &Payload) -> rewrite_handler::Verdict {
      if Options::load().incoming
         && let Some(text) = payload.content().as_deref().and_then(unindent_blocks)
      {
         let _ = set_content(payload, &text);
      }
      rewrite_handler::Verdict::Keep
   }
}
