use std::cell::RefCell;

use sunbird::plugin::{
   entities::Message,
   ui::{
      Action,
      Choice,
      MessageAction,
      add_message_action,
      insert_composer,
      toast,
   },
};

thread_local! {
   static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
}

struct QuickMention;

#[sunbird_sdk::plugin(
   description: "Adds a message action that mentions the message's author in the message box",
   version: "1.0.0",
   author: "kemo, JannickDEV",
)]
impl Plugin for QuickMention {
   async fn init() -> Result<(), String> {
      let action = add_message_action(0, &MessageAction {
         row:         Choice {
            label:  "Mention".to_owned(),
            icon:   None,
            danger: false,
         },
         priority:    0,
         conditional: false,
         children:    Vec::new(),
      })
      .map_err(|err| err.name())?;
      ACTION.set(Some(action));
      Ok(())
   }

   async fn message_action(_tag: u32, _child: Option<u32>, message: &Message) {
      let Some(author) = message.author().and_then(|author| author.id()) else {
         toast("Couldn't tell who sent this message");
         return;
      };
      if insert_composer(&format!("<@{author}> ")).is_err() {
         toast("Couldn't type in the message box");
      }
   }
}
