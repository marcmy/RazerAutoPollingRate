use std::collections::HashSet;

use crate::config::game_metadata::normalize_metadata_id;
use crate::config::rules::{normalize_executable_path, normalize_process_name};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameActivityState {
    Inactive,
    Active,
    Ambiguous,
}

#[derive(Debug, Clone)]
pub struct ActivityCardRef<'a> {
    pub id: &'a str,
    pub executable_path: Option<&'a str>,
    pub process_name: Option<&'a str>,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ActivityRuntimeRef<'a> {
    pub enabled: bool,
    pub matched_process: Option<&'a str>,
    pub matched_executable_path: Option<&'a str>,
    pub matched_process_name: Option<&'a str>,
    pub game_id: Option<&'a str>,
}

pub fn get_game_activity(
    card: &ActivityCardRef<'_>,
    runtime: &ActivityRuntimeRef<'_>,
    all_cards: &[ActivityCardRef<'_>],
) -> GameActivityState {
    if card.hidden || !runtime.enabled || runtime.matched_process.is_none() {
        return GameActivityState::Inactive;
    }

    if let Some(rt_game_id) = runtime.game_id.filter(|s| !s.trim().is_empty()) {
        if normalize_metadata_id(card.id) == normalize_metadata_id(rt_game_id) {
            return GameActivityState::Active;
        }
    }

    if let Some(rt_exe) = runtime
        .matched_executable_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(card_exe) = card
            .executable_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return if normalize_executable_path(card_exe) == normalize_executable_path(rt_exe) {
                GameActivityState::Active
            } else {
                GameActivityState::Inactive
            };
        }
    }

    let rt_name = runtime
        .matched_process_name
        .or(runtime.matched_process)
        .map(|s| normalize_process_name(crate::config::rules::win32_basename(s)))
        .filter(|s| !s.is_empty());
    let card_name = card
        .process_name
        .map(normalize_process_name)
        .filter(|s| !s.is_empty());

    let (Some(rt_name), Some(card_name)) = (rt_name, card_name) else {
        return GameActivityState::Inactive;
    };
    if rt_name != card_name {
        return GameActivityState::Inactive;
    }

    // If Windows exposed an exact executable path that didn't match this card's executable path,
    // we already returned Inactive above. Here either runtime has no executable path or card has no path.
    if runtime
        .matched_executable_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
        && card
            .executable_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some()
    {
        let distinct_paths: HashSet<String> = all_cards
            .iter()
            .filter(|other| !other.hidden)
            .filter(|other| {
                other.process_name.map(normalize_process_name).as_deref()
                    == Some(card_name.as_str())
            })
            .filter_map(|other| {
                other
                    .executable_path
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(normalize_executable_path)
            })
            .collect();
        if distinct_paths.len() > 1 {
            return GameActivityState::Ambiguous;
        }
    }

    GameActivityState::Active
}
