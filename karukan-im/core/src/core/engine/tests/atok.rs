//! Tests for ATOK-style keymap, 2-stage Space conversion, segment resizing,
//! partial commit, bare digit selection, and composing suggestion focus.

use super::*;
use crate::core::preedit::AttributeType;

fn atok_engine() -> InputMethodEngine {
    InputMethodEngine::with_config(EngineConfig {
        keymap: KeymapStyle::Atok,
        ..EngineConfig::default()
    })
}

fn has_show_candidates(result: &EngineResult) -> bool {
    result
        .actions
        .iter()
        .any(|a| matches!(a, EngineAction::ShowCandidates(_)))
}

fn has_hide_candidates(result: &EngineResult) -> bool {
    result
        .actions
        .iter()
        .any(|a| matches!(a, EngineAction::HideCandidates))
}

fn committed(result: &EngineResult) -> Option<String> {
    result.actions.iter().find_map(|a| match a {
        EngineAction::Commit(text) => Some(text.clone()),
        _ => None,
    })
}

#[test]
fn test_atok_two_stage_space_conversion() {
    let mut engine = atok_engine();
    engine.dicts.user = Some(std::sync::Arc::new(dict_from_json(
        r#"[{"reading":"あい","candidates":[
            {"surface":"愛","score":1.0},
            {"surface":"藍","score":2.0},
            {"surface":"相","score":3.0}
        ]}]"#,
    )));

    type_keys(&mut engine, "ai");

    // 1st Space: Stage 1 (preedit conversion only, popup hidden)
    let r1 = engine.process_key(&press_key(Keysym::SPACE));
    assert!(r1.consumed);
    assert!(matches!(engine.state(), InputState::Conversion { .. }));
    assert!(has_hide_candidates(&r1));
    assert!(!has_show_candidates(&r1));
    assert_eq!(engine.preedit().unwrap().text(), "愛");
    assert_eq!(
        engine.preedit().unwrap().attributes()[0].attr_type,
        AttributeType::Highlight
    );

    // 2nd Space: Stage 2 (candidate popup opens and advances to 2nd candidate)
    let r2 = engine.process_key(&press_key(Keysym::SPACE));
    assert!(r2.consumed);
    assert!(has_show_candidates(&r2));
    assert_eq!(engine.candidates().unwrap().selected_text(), Some("藍"));
    assert_eq!(engine.preedit().unwrap().text(), "藍");
}

#[test]
fn test_atok_segment_resize_and_focus_move() {
    let mut engine = atok_engine();
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[
            {"reading":"きょうは","candidates":[{"surface":"今日は","score":1.0}]},
            {"reading":"きょう","candidates":[{"surface":"今日","score":1.0}]},
            {"reading":"は","candidates":[{"surface":"は","score":1.0}]}
        ]"#,
    )));

    type_keys(&mut engine, "kyouha");
    // 1st Space: single segment "きょうは" -> "今日は"
    engine.process_key(&press_key(Keysym::SPACE));
    assert_eq!(engine.preedit().unwrap().text(), "今日は");

    // Shrink by 1 char with Left: ["きょう", "は"]
    let r = engine.process_key(&press_key(Keysym::LEFT));
    assert!(r.consumed);
    assert!(has_hide_candidates(&r));
    let preedit = engine.preedit().unwrap();
    assert_eq!(preedit.text(), "今日は");
    assert_eq!(preedit.attributes().len(), 2);
    assert_eq!(preedit.attributes()[0].attr_type, AttributeType::Highlight);
    assert_eq!(preedit.attributes()[1].attr_type, AttributeType::Underline);
    assert_eq!(preedit.caret(), 0);
    assert_eq!(engine.state().reading(), Some("きょう"));

    // Move focus right with Shift+Right: focuses "は"
    let r = engine.process_key(&press_shift_key(Keysym::RIGHT));
    assert!(r.consumed);
    let preedit = engine.preedit().unwrap();
    assert_eq!(preedit.attributes()[0].attr_type, AttributeType::Underline);
    assert_eq!(preedit.attributes()[1].attr_type, AttributeType::Highlight);
    assert_eq!(preedit.caret(), "今日".chars().count());
    assert_eq!(engine.state().reading(), Some("は"));

    // Shift+Left moves back to "きょう"
    engine.process_key(&press_shift_key(Keysym::LEFT));
    assert_eq!(engine.state().reading(), Some("きょう"));

    // Ctrl+K shrinks further: ["きょ", "うは"]
    engine.process_key(&press_ctrl(Keysym::KEY_K));
    assert_eq!(engine.state().reading(), Some("きょ"));

    // Ctrl+L expands back: ["きょう", "は"]
    engine.process_key(&press_ctrl(Keysym::KEY_L));
    assert_eq!(engine.state().reading(), Some("きょう"));

    // Expanding once more merges back to 1 segment: ["きょうは"]
    engine.process_key(&press_ctrl(Keysym::KEY_L));
    assert_eq!(engine.state().reading(), Some("きょうは"));
    assert_eq!(engine.preedit().unwrap().attributes().len(), 1);

    // Home / End after splitting
    engine.process_key(&press_key(Keysym::LEFT));
    engine.process_key(&press_key(Keysym::END));
    assert_eq!(engine.state().reading(), Some("は"));
    engine.process_key(&press_key(Keysym::HOME));
    assert_eq!(engine.state().reading(), Some("きょう"));
}

#[test]
fn test_atok_segment_shrink_clamps_at_one_char() {
    let mut engine = atok_engine();
    type_keys(&mut engine, "ai");
    engine.process_key(&press_key(Keysym::SPACE));
    engine.process_key(&press_key(Keysym::LEFT));
    assert_eq!(engine.state().reading(), Some("あ"));
    // Further shrink must stay at 1 char
    engine.process_key(&press_key(Keysym::LEFT));
    assert_eq!(engine.state().reading(), Some("あ"));
}

#[test]
fn test_atok_partial_commit_down_and_escape_keeps_remainder() {
    let mut engine = atok_engine();
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[
            {"reading":"きょう","candidates":[{"surface":"今日","score":1.0}]},
            {"reading":"あめ","candidates":[{"surface":"雨","score":1.0}]}
        ]"#,
    )));

    type_keys(&mut engine, "kyouame");
    engine.process_key(&press_key(Keysym::SPACE));
    // Shrink 2 chars: ["きょう", "あめ"]
    engine.process_key(&press_key(Keysym::LEFT));
    engine.process_key(&press_key(Keysym::LEFT));
    assert_eq!(engine.state().reading(), Some("きょう"));

    // Stage 1 Down performs partial commit
    let r = engine.process_key(&press_key(Keysym::DOWN));
    assert!(r.consumed);
    assert!(
        matches!(r.actions.first(), Some(EngineAction::Commit(t)) if t == "今日"),
        "Commit must precede UpdatePreedit, got: {:?}",
        r.actions
    );
    assert!(matches!(engine.state(), InputState::Conversion { .. }));
    assert_eq!(engine.state().reading(), Some("あめ"));
    assert_eq!(engine.preedit().unwrap().text(), "雨");

    // Escape after partial commit returns only the remaining reading in hiragana
    let r_esc = engine.process_key(&press_key(Keysym::ESCAPE));
    assert!(r_esc.consumed);
    assert!(matches!(engine.state(), InputState::Composing { .. }));
    assert_eq!(engine.input_buf.reading(), "あめ");
    assert_eq!(engine.preedit().unwrap().text(), "あめ");
}

#[test]
fn test_atok_ctrl_n_partial_commit_in_stage2() {
    let mut engine = atok_engine();
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[
            {"reading":"あい","candidates":[
                {"surface":"愛","score":1.0},
                {"surface":"藍","score":2.0}
            ]},
            {"reading":"うえ","candidates":[{"surface":"上","score":1.0}]}
        ]"#,
    )));

    type_keys(&mut engine, "aiue");
    engine.process_key(&press_key(Keysym::SPACE));
    engine.process_key(&press_key(Keysym::LEFT));
    engine.process_key(&press_key(Keysym::LEFT));
    assert_eq!(engine.state().reading(), Some("あい"));

    // Open Stage 2 and move to "藍"
    engine.process_key(&press_key(Keysym::SPACE));
    assert_eq!(engine.candidates().unwrap().selected_text(), Some("藍"));

    // Ctrl+N in Stage 2 commits the highlighted candidate up to focus
    let r = engine.process_key(&press_ctrl(Keysym::KEY_N));
    assert!(
        matches!(r.actions.first(), Some(EngineAction::Commit(t)) if t == "藍"),
        "Expected partial commit of '藍', got: {:?}",
        r.actions
    );
    assert_eq!(engine.state().reading(), Some("うえ"));
}

#[test]
fn test_atok_bare_digit_selection_advances_then_commits() {
    let mut engine = atok_engine();
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[
            {"reading":"あい","candidates":[
                {"surface":"愛","score":1.0},
                {"surface":"藍","score":2.0}
            ]},
            {"reading":"うえ","candidates":[
                {"surface":"上","score":1.0},
                {"surface":"飢え","score":2.0}
            ]}
        ]"#,
    )));

    type_keys(&mut engine, "aiue");
    engine.process_key(&press_key(Keysym::SPACE));
    engine.process_key(&press_key(Keysym::LEFT));
    engine.process_key(&press_key(Keysym::LEFT));

    // Open Stage 2 on "あい"
    engine.process_key(&press_key(Keysym::SPACE));
    // Select candidate 2 ("藍") with bare digit '2' -> advances to "うえ" in Stage 1
    let r = engine.process_key(&press('2'));
    assert!(committed(&r).is_none());
    assert!(has_hide_candidates(&r));
    assert_eq!(engine.state().reading(), Some("うえ"));
    assert_eq!(engine.preedit().unwrap().text(), "藍上");

    // Open Stage 2 on final segment "うえ" and select candidate 2 ("飢え") -> commits all
    engine.process_key(&press_key(Keysym::SPACE));
    let r2 = engine.process_key(&press('2'));
    assert_eq!(committed(&r2).as_deref(), Some("藍飢え"));
    assert!(matches!(engine.state(), InputState::Empty));
}

#[test]
fn test_atok_prefix_learning_does_not_duplicate_on_resized_segment() {
    let mut engine = atok_engine();
    let mut cache = LearningCache::new(LearningConfig::default());
    cache.record("きょうはいいてんき", "今日はいい天気");
    engine.learning = Some(SharedLearningCache::new(cache));
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[{"reading":"きょうは","candidates":[{"surface":"今日は","score":1.0}]}]"#,
    )));

    type_keys(&mut engine, "kyouhaiitenki");
    engine.process_key(&press_key(Keysym::SPACE));
    // Resize down to "きょうは"
    for _ in 0..5 {
        engine.process_key(&press_key(Keysym::LEFT));
    }
    assert_eq!(engine.state().reading(), Some("きょうは"));
    assert_eq!(engine.preedit().unwrap().text(), "今日はいいてんき");

    // Open Stage 2 on "きょうは": full-sentence learning must NOT appear
    engine.process_key(&press_key(Keysym::SPACE));
    let texts: Vec<&str> = engine
        .candidates()
        .unwrap()
        .candidates()
        .iter()
        .map(|c| c.text.as_str())
        .collect();
    assert!(
        !texts.contains(&"今日はいい天気"),
        "prefix learning leaked into partial segment: {texts:?}"
    );
}

#[test]
fn test_atok_per_segment_transliteration() {
    let mut engine = atok_engine();
    type_keys(&mut engine, "aiue");
    engine.process_key(&press_key(Keysym::SPACE));
    engine.process_key(&press_key(Keysym::LEFT));
    engine.process_key(&press_key(Keysym::LEFT));
    assert_eq!(engine.state().reading(), Some("あい"));

    // F7 transliterates only the focused segment "あい" -> "アイ"
    let r = engine.process_key(&press_key(Keysym::F7));
    assert!(r.consumed);
    assert!(has_show_candidates(&r));
    assert_eq!(engine.preedit().unwrap().text(), "アイうえ");

    // F10 transliterates only the focused segment's keystrokes "ai"
    engine.process_key(&press_key(Keysym::F10));
    assert_eq!(engine.preedit().unwrap().text(), "aiうえ");
    // Repeat F10 cycles case: ai -> AI
    engine.process_key(&press_key(Keysym::F10));
    assert_eq!(engine.preedit().unwrap().text(), "AIうえ");
}

#[test]
fn test_atok_composing_suggestion_focus_and_commit() {
    let mut engine = InputMethodEngine::with_config(EngineConfig {
        keymap: KeymapStyle::Atok,
        candidate_window: CandidateWindow::Conversion,
        ..EngineConfig::default()
    });
    let mut cache = LearningCache::new(LearningConfig::default());
    cache.record("わせだ", "早稲田");
    cache.record("わせだだいがく", "早稲田大学");
    engine.learning = Some(SharedLearningCache::new(cache));

    type_keys(&mut engine, "wase");
    assert!(matches!(engine.state(), InputState::Composing { .. }));

    // Tab focuses suggestions even when candidate_window = "conversion"
    let r = engine.process_key(&press_key(Keysym::TAB));
    assert!(r.consumed);
    assert!(engine.suggestion_focused);
    assert!(has_show_candidates(&r));
    let first = engine
        .shown_suggestions
        .selected_text()
        .unwrap()
        .to_string();
    assert!(!first.is_empty());

    // Move next with Tab / Ctrl+N, then Escape exits focus back to Composing
    engine.process_key(&press_key(Keysym::TAB));
    let second = engine
        .shown_suggestions
        .selected_text()
        .unwrap()
        .to_string();
    assert_ne!(first, second);

    let r_esc = engine.process_key(&press_key(Keysym::ESCAPE));
    assert!(r_esc.consumed);
    assert!(!engine.suggestion_focused);
    assert!(matches!(engine.state(), InputState::Composing { .. }));
    assert_eq!(engine.input_buf.reading(), "わせ");

    // Ctrl+N enters suggestion focus and Enter commits selected candidate
    engine.process_key(&press_ctrl(Keysym::KEY_N));
    assert!(engine.suggestion_focused);
    let expected = engine
        .shown_suggestions
        .selected_text()
        .unwrap()
        .to_string();
    let r_enter = engine.process_key(&press_key(Keysym::RETURN));
    assert_eq!(committed(&r_enter).as_deref(), Some(expected.as_str()));
    assert!(matches!(engine.state(), InputState::Empty));
}

#[test]
fn test_atok_ctrl_k_and_ctrl_l_in_composing_move_caret() {
    let mut engine = atok_engine();
    type_keys(&mut engine, "aiu");
    assert_eq!(engine.input_buf.cursor(), 3);

    // Ctrl+K moves caret left (no longer katakana conversion in ATOK mode)
    let r = engine.process_key(&press_ctrl(Keysym::KEY_K));
    assert!(r.consumed);
    assert!(matches!(engine.state(), InputState::Composing { .. }));
    assert_eq!(engine.input_buf.cursor(), 2);

    // Ctrl+L moves caret right
    engine.process_key(&press_ctrl(Keysym::KEY_L));
    assert_eq!(engine.input_buf.cursor(), 3);
}

#[test]
fn test_atok_live_conversion_first_space_opens_candidates() {
    let mut engine = InputMethodEngine::with_config(EngineConfig {
        keymap: KeymapStyle::Atok,
        live_conversion: true,
        ..EngineConfig::default()
    });
    engine.dicts.user = Some(std::sync::Arc::new(dict_from_json(
        r#"[{"reading":"あい","candidates":[
            {"surface":"愛","score":1.0},
            {"surface":"藍","score":2.0},
            {"surface":"相","score":3.0}
        ]}]"#,
    )));

    type_keys(&mut engine, "ai");

    // With live conversion ON, 1st Space opens Stage 2 directly on top candidate
    let r1 = engine.process_key(&press_key(Keysym::SPACE));
    assert!(r1.consumed);
    assert!(matches!(engine.state(), InputState::Conversion { .. }));
    assert!(has_show_candidates(&r1));
    assert!(!has_hide_candidates(&r1));
    assert_eq!(engine.candidates().unwrap().selected_text(), Some("愛"));

    // 2nd Space advances to 2nd candidate
    let r2 = engine.process_key(&press_key(Keysym::SPACE));
    assert!(has_show_candidates(&r2));
    assert_eq!(engine.candidates().unwrap().selected_text(), Some("藍"));

    // Bare digit '2' selects "藍" and commits
    let r3 = engine.process_key(&press('2'));
    assert_eq!(committed(&r3).as_deref(), Some("藍"));
    assert!(matches!(engine.state(), InputState::Empty));

    // Toggle live conversion OFF via Ctrl+Shift+L -> restores 2-stage Space
    engine.process_key(&press_ctrl_shift(Keysym::KEY_L));
    type_keys(&mut engine, "ai");
    let r_off1 = engine.process_key(&press_key(Keysym::SPACE));
    assert!(has_hide_candidates(&r_off1));
    assert!(!has_show_candidates(&r_off1));
    let r_off2 = engine.process_key(&press_key(Keysym::SPACE));
    assert!(has_show_candidates(&r_off2));
    assert_eq!(engine.candidates().unwrap().selected_text(), Some("藍"));
}

#[test]
fn test_atok_multi_segment_commit_learns_combined_phrase_for_live_preedit() {
    let mut engine = InputMethodEngine::with_config(EngineConfig {
        keymap: KeymapStyle::Atok,
        live_conversion: true,
        ..EngineConfig::default()
    });
    engine.learning = Some(SharedLearningCache::new(LearningCache::new(
        LearningConfig::default(),
    )));
    seed_model_cache(&mut engine, "ゼンモンセイカイ", "", &["全問精解"]);
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[
            {"reading":"ぜんもん","candidates":[{"surface":"全問","score":1.0}]},
            {"reading":"せいかい","candidates":[{"surface":"正解","score":1.0}]}
        ]"#,
    )));

    type_keys(&mut engine, "zenmonseikai");
    assert_eq!(engine.preedit().unwrap().text(), "全問精解");

    // Open conversion and resize to ["ぜんもん", "せいかい"]
    engine.process_key(&press_key(Keysym::SPACE));
    for _ in 0..4 {
        engine.process_key(&press_key(Keysym::LEFT));
    }
    assert_eq!(engine.state().reading(), Some("ぜんもん"));
    assert_eq!(engine.preedit().unwrap().text(), "全問正解");

    // Commit all segments with Enter
    let r = engine.process_key(&press_key(Keysym::RETURN));
    assert_eq!(committed(&r).as_deref(), Some("全問正解"));

    let learning = engine.learning.as_ref().unwrap();
    assert_eq!(learning.lookup("ぜんもん")[0].0, "全問");
    assert_eq!(learning.lookup("せいかい")[0].0, "正解");
    assert_eq!(learning.lookup("ぜんもんせいかい")[0].0, "全問正解");

    // Typing again with live conversion ON must show learned "全問正解" immediately
    type_keys(&mut engine, "zenmonseikai");
    assert_eq!(engine.preedit().unwrap().text(), "全問正解");
}

#[test]
fn test_atok_partial_commits_learn_combined_phrase_unless_non_learnable() {
    let mut engine = atok_engine();
    engine.learning = Some(SharedLearningCache::new(LearningCache::new(
        LearningConfig::default(),
    )));
    engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
        r#"[
            {"reading":"ぜんもん","candidates":[{"surface":"全問","score":1.0}]},
            {"reading":"せいかい","candidates":[{"surface":"正解","score":1.0}]}
        ]"#,
    )));

    // Learnable partial commit (Ctrl+N) followed by Enter records combined phrase
    type_keys(&mut engine, "zenmonseikai");
    engine.process_key(&press_key(Keysym::SPACE));
    for _ in 0..4 {
        engine.process_key(&press_key(Keysym::LEFT));
    }
    let r1 = engine.process_key(&press_ctrl(Keysym::KEY_N));
    assert_eq!(committed(&r1).as_deref(), Some("全問"));
    let r2 = engine.process_key(&press_key(Keysym::RETURN));
    assert_eq!(committed(&r2).as_deref(), Some("正解"));
    assert_eq!(
        engine.learning.as_ref().unwrap().lookup("ぜんもんせいかい")[0].0,
        "全問正解"
    );

    // Session containing a non-learnable F10 alphanumeric segment must NOT record combined phrase
    let mut engine = atok_engine();
    engine.learning = Some(SharedLearningCache::new(LearningCache::new(
        LearningConfig::default(),
    )));
    type_keys(&mut engine, "aiue");
    engine.process_key(&press_key(Keysym::SPACE));
    engine.process_key(&press_key(Keysym::LEFT));
    engine.process_key(&press_key(Keysym::LEFT));
    // Transliterate "あい" -> "ai" (non-learnable)
    engine.process_key(&press_key(Keysym::F10));
    engine.process_key(&press_ctrl(Keysym::KEY_N));
    engine.process_key(&press_key(Keysym::RETURN));
    assert!(
        engine
            .learning
            .as_ref()
            .unwrap()
            .lookup("あいうえ")
            .is_empty(),
        "combined phrase must not be recorded when a segment was non-learnable"
    );
}
