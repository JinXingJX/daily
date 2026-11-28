//! Single source of truth for built-in plugin metadata (IDs, display names,
//! category accent marks, and Omnibar context tokens).

use crate::theme::Cat;

pub const JOURNAL_ID: &str = "local.daily_journal";
pub const WRITER_ID: &str = "daily.writer";
pub const TIMELINE_ID: &str = "daily.trading_timeline";
pub const SHORT_DRAMA_ID: &str = "daily.short_drama";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinPlugin {
    Journal,
    Writer,
    Timeline,
    ShortDrama,
}

impl BuiltinPlugin {
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            JOURNAL_ID => Some(Self::Journal),
            WRITER_ID => Some(Self::Writer),
            TIMELINE_ID => Some(Self::Timeline),
            SHORT_DRAMA_ID => Some(Self::ShortDrama),
            _ => None,
        }
    }

    pub const fn id(self) -> &'static str {
        match self {
            Self::Journal => JOURNAL_ID,
            Self::Writer => WRITER_ID,
            Self::Timeline => TIMELINE_ID,
            Self::ShortDrama => SHORT_DRAMA_ID,
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Journal => "日记",
            Self::Writer => "Writer",
            Self::Timeline => "交易 Timeline",
            Self::ShortDrama => "短剧工坊",
        }
    }

    pub const fn context_token(self) -> &'static str {
        match self {
            Self::Journal => "@Journal",
            Self::Writer => "@Writer",
            Self::Timeline => "@Timeline",
            Self::ShortDrama => "@ShortDrama",
        }
    }

    pub const fn cat(self) -> Cat {
        match self {
            Self::Journal => Cat::Olive,
            Self::Writer => Cat::Lilac,
            Self::Timeline => Cat::Slate,
            Self::ShortDrama => Cat::Mustard,
        }
    }
}

pub fn plugin_cat(id: &str) -> Cat {
    BuiltinPlugin::from_id(id).map_or(Cat::Charcoal, BuiltinPlugin::cat)
}

pub fn plugin_display_name(id: &str) -> &'static str {
    BuiltinPlugin::from_id(id).map_or("原生扩展", BuiltinPlugin::display_name)
}

pub fn plugin_label(id: &str) -> &str {
    match BuiltinPlugin::from_id(id) {
        Some(plugin) => plugin.display_name(),
        None => id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_plugin_round_trips_id_and_metadata() {
        for plugin in [
            BuiltinPlugin::Journal,
            BuiltinPlugin::Writer,
            BuiltinPlugin::Timeline,
            BuiltinPlugin::ShortDrama,
        ] {
            assert_eq!(BuiltinPlugin::from_id(plugin.id()), Some(plugin));
            assert_eq!(plugin_cat(plugin.id()), plugin.cat());
            assert_eq!(plugin_display_name(plugin.id()), plugin.display_name());
            assert!(plugin.context_token().starts_with('@'));
        }
        assert_eq!(BuiltinPlugin::from_id("unknown.ext"), None);
        assert_eq!(plugin_cat("unknown.ext"), Cat::Charcoal);
        assert_eq!(plugin_display_name("unknown.ext"), "原生扩展");
        assert_eq!(plugin_label("unknown.ext"), "unknown.ext");
    }
}
