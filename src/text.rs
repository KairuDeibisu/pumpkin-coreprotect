//! What is sent, and to whom.

use pumpkin_plugin_api::{Player, command::CommandSender, text::TextComponent, uuid};

use crate::state;

/// `coreprotect.` in CoreProtect. Pumpkin wants the name of the plugin first.
pub const NAMESPACE: &str = "pumpkin-coreprotect:";

/// `§` codes work in all texts.
pub struct Text(TextComponent);

pub fn text(text: &str) -> Text {
    Text(TextComponent::from_legacy_string(text))
}

impl Text {
    pub fn add(self, child: Self) -> Self {
        Self(self.0.add_child(child.0))
    }
    pub fn hover(self, hover: &str) -> Self {
        Self(self.0.hover_show_text(TextComponent::from_legacy_string(hover)))
    }
    pub fn run(self, command: &str) -> Self {
        Self(self.0.click_run_command(command))
    }
}

/// Without color codes, for what players wrote.
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| *c != '§').collect()
}

/// `{zero|one}` of a phrase.
pub fn plural<'a>(count: u64, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

/// `12,345 blocks`
pub fn amount(count: u64, one: &str, many: &str) -> String {
    format!("{} {}", grouped(count), plural(count, one, many))
}

pub fn grouped(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

enum To {
    Sender(CommandSender),
    Player,
}

/// Who gave a command or inspects a block.
pub struct User {
    to: To,
    pub player: Option<Player>,
    /// The UUID of the player, or nothing for the console.
    pub key: String,
}

impl User {
    pub fn sender(sender: CommandSender) -> Self {
        let player = sender.as_player();
        let key = player.as_ref().map_or_else(String::new, |p| uuid::to_string(p.get_id()));
        Self { to: To::Sender(sender), player, key }
    }
    pub fn player(player: Player) -> Self {
        let key = uuid::to_string(player.get_id());
        Self { to: To::Player, player: Some(player), key }
    }

    pub fn send(&self, text: Text) {
        match (&self.to, &self.player) {
            (To::Sender(sender), _) => sender.send_message(text.0),
            (To::Player, Some(player)) => player.send_system_message(text.0, false),
            (To::Player, None) => {}
        }
    }
    /// With CoreProtect's name in front.
    pub fn tell(&self, message: &str) {
        self.send(text(&format!("§3CoreProtect §f- {message}")));
    }

    /// A permission set for the player, or for a group of them with `.*`, counts first. Otherwise
    /// operators may do everything and others nothing. The console may do everything.
    pub fn may(&self, node: &str) -> bool {
        let Some(player) = &self.player else { return true };
        may(player, node)
    }
}

pub fn may(player: &Player, node: &str) -> bool {
    use pumpkin_plugin_api::permission::PermissionLevel as Level;
    let node = format!("{NAMESPACE}{node}");
    let mut group = node.as_str();
    if let Some(set) = player.has_permission_set(&node) {
        return set;
    }
    while let Some((parent, _)) = group.rsplit_once('.') {
        if let Some(set) = player.has_permission_set(&format!("{parent}.*")) {
            return set;
        }
        group = parent;
    }
    if let Some(set) = player.has_permission_set(&format!("{NAMESPACE}*")) {
        return set;
    }
    !matches!(player.get_permission_level(), Level::Zero | Level::One)
}

pub fn is_inspecting(player: &Player) -> bool {
    state().inspecting.contains(&uuid::to_string(player.get_id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        assert_eq!(amount(1, "block", "blocks"), "1 block");
        assert_eq!(amount(0, "block", "blocks"), "0 blocks");
        assert_eq!((grouped(999), grouped(1000), grouped(1_234_567)), ("999".into(), "1,000".into(), "1,234,567".into()));
        assert_eq!(clean("§cRed"), "cRed");
    }
}
