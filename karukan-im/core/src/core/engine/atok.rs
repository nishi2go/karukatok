//! ATOK-style segmented conversion, 2-stage Space workflow, segment resizing,
//! and partial commit.
//!
//! Active only when `config.keymap == KeymapStyle::Atok`. The default keymap
//! never constructs `self.segments`, so upstream behavior is completely
//! unchanged.

use super::filter::source_for_key;
use super::transliterate::Transliteration;
use super::*;
use crate::core::preedit::{AttributeType, PreeditSegment};

/// One convertible segment inside an ATOK conversion session.
#[derive(Debug, Clone)]
pub(in crate::core) struct ConversionSegment {
    /// Settled hiragana reading for this segment (always ≥ 1 char).
    pub reading: String,
    /// Currently chosen surface text for this segment.
    pub text: String,
    /// Source that produced `text`.
    pub source: Option<CandidateSource>,
    /// Reading to record in the learning cache on commit (`None` disables
    /// learning for this segment, e.g. dates or F9/F10 transliterations).
    pub learning_reading: Option<String>,
    /// Cached candidate list for this segment (invalidated when resized or
    /// when a preceding segment changes).
    pub cached_candidates: Option<CandidateList>,
}

/// Active ATOK segmented conversion state.
#[derive(Debug, Clone)]
pub(in crate::core) struct SegmentedConversion {
    pub segments: Vec<ConversionSegment>,
    /// Index of the currently focused segment (`0..segments.len()`).
    pub focus: usize,
    /// `false` = Stage 1 (inline preedit conversion only, popup hidden);
    /// `true` = Stage 2 (candidate list popup open for `segments[focus]`).
    pub candidate_list_open: bool,
    /// Whether this conversion consults the learning cache.
    pub learning: LearningLookup,
    /// Accumulated `(reading, surface)` of partially committed learnable
    /// segments in this uninterrupted conversion session (`None` once a
    /// non-learnable segment was committed).
    pub committed_prefix: Option<(String, String)>,
}

impl InputMethodEngine {
    /// Start an ATOK 2-stage segmented conversion (Stage 1).
    pub(super) fn start_atok_conversion(&mut self, learning: LearningLookup) -> EngineResult {
        let reading = self.input_buf.settled_reading(&self.converters.romaji);
        let prev_suggest_text = self.live_text_with_pending();
        self.live.shown = false;

        if reading.is_empty() {
            return EngineResult::consumed();
        }

        let chars: Vec<char> = reading.chars().collect();
        let raw_groups = self.split_chunks(&chars);
        let groups: Vec<String> = raw_groups.into_iter().filter(|g| !g.is_empty()).collect();
        if groups.is_empty() {
            return EngineResult::consumed();
        }

        let single_segment = groups.len() == 1;
        let mut segments = Vec::with_capacity(groups.len());
        let mut preceding_text = String::new();
        for seg_reading in groups {
            let fallback_prev = single_segment
                .then_some(prev_suggest_text.as_str())
                .filter(|s| !s.is_empty() && *s != seg_reading);
            let seg =
                self.build_segment_top1(&seg_reading, &preceding_text, learning, fallback_prev);
            preceding_text.push_str(&seg.text);
            segments.push(seg);
        }

        self.segments = Some(SegmentedConversion {
            segments,
            focus: 0,
            candidate_list_open: false,
            learning,
            committed_prefix: Some((String::new(), String::new())),
        });
        if self.live.enabled {
            let list = self.ensure_focused_segment_candidates();
            return self.render_atok_stage2(list, None);
        }
        self.render_atok_stage1(None)
    }

    /// Compute a single segment's top-1 conversion without prefix matching,
    /// so a previously learned full sentence never duplicates the remainder
    /// of a resized partial segment.
    fn build_segment_top1(
        &mut self,
        seg_reading: &str,
        preceding_converted: &str,
        learning: LearningLookup,
        prev_suggest_fallback: Option<&str>,
    ) -> ConversionSegment {
        // 1. Exact learning cache hit (never prefix lookup).
        if learning == LearningLookup::Use
            && let Some((surface, _)) = self
                .learning
                .as_ref()
                .and_then(|c| c.lookup(seg_reading).into_iter().next())
        {
            return ConversionSegment {
                reading: seg_reading.to_string(),
                text: surface,
                source: Some(CandidateSource::Learning),
                learning_reading: Some(seg_reading.to_string()),
                cached_candidates: None,
            };
        }

        // 2. Exact user dictionary hit.
        if let Some(cand) = self
            .dicts
            .user
            .as_ref()
            .and_then(|d| d.exact_match_search(seg_reading))
            .and_then(|r| r.candidates.first())
        {
            return ConversionSegment {
                reading: seg_reading.to_string(),
                text: cand.surface.clone(),
                source: Some(CandidateSource::UserDictionary),
                learning_reading: Some(seg_reading.to_string()),
                cached_candidates: None,
            };
        }

        // 3. Model greedy top-1 with preceding segment text as left context.
        let base_ctx = self.truncate_context_for_api();
        let lctx = self.lctx_for(&base_ctx, preceding_converted);
        if let Some(raw) = self
            .run_kana_kanji_conversion(seg_reading, &lctx, 1, Budget::Live)
            .into_iter()
            .next()
        {
            let text = self.settle_text(&raw);
            return ConversionSegment {
                reading: seg_reading.to_string(),
                text,
                source: Some(CandidateSource::Model),
                learning_reading: Some(seg_reading.to_string()),
                cached_candidates: None,
            };
        }

        // 3b. Preserve live-conversion display text for single-segment input
        // when the model returned nothing.
        if let Some(prev) = prev_suggest_fallback {
            return ConversionSegment {
                reading: seg_reading.to_string(),
                text: self.settle_text(prev),
                source: Some(CandidateSource::Model),
                learning_reading: Some(seg_reading.to_string()),
                cached_candidates: None,
            };
        }

        // 4. Exact system dictionary hit.
        if let Some(cand) = self
            .dicts
            .system
            .as_ref()
            .and_then(|d| d.exact_match_search(seg_reading))
            .and_then(|r| r.candidates.first())
        {
            return ConversionSegment {
                reading: seg_reading.to_string(),
                text: cand.surface.clone(),
                source: Some(CandidateSource::Dictionary),
                learning_reading: Some(seg_reading.to_string()),
                cached_candidates: None,
            };
        }

        // 5. Raw reading fallback.
        ConversionSegment {
            reading: seg_reading.to_string(),
            text: seg_reading.to_string(),
            source: Some(CandidateSource::Fallback),
            learning_reading: Some(seg_reading.to_string()),
            cached_candidates: None,
        }
    }

    /// Concatenated surface text of segments `0..end`.
    pub(super) fn atok_preceding_text(&self, end: usize) -> String {
        let Some(sc) = &self.segments else {
            return String::new();
        };
        sc.segments[..end.min(sc.segments.len())]
            .iter()
            .map(|s| s.text.as_str())
            .collect()
    }

    /// Build the multi-segment preedit: focused segment highlighted, others
    /// underlined, caret at the start of the focused segment so fcitx5 aligns
    /// the candidate popup directly underneath it.
    pub(super) fn build_atok_preedit(&self) -> Preedit {
        let Some(sc) = &self.segments else {
            return Preedit::new();
        };
        let mut caret = 0;
        let mut preedit_segments = Vec::with_capacity(sc.segments.len());
        let mut pos = 0;
        for (i, seg) in sc.segments.iter().enumerate() {
            let attr = if i == sc.focus {
                caret = pos;
                AttributeType::Highlight
            } else {
                AttributeType::Underline
            };
            pos += seg.text.chars().count();
            preedit_segments.push(PreeditSegment::new(seg.text.clone(), attr));
        }
        Preedit::from_segments(preedit_segments, caret)
    }

    /// Build or retrieve the full candidate list for the currently focused
    /// segment. Uses exact-only lookups when multiple segments exist so
    /// partial segments never pull longer prefix completions.
    fn ensure_focused_segment_candidates(&mut self) -> CandidateList {
        let (is_multi, reading, learning, current_text, cached) = {
            let Some(sc) = &self.segments else {
                return CandidateList::new(Vec::new());
            };
            let seg = &sc.segments[sc.focus];
            (
                sc.segments.len() > 1,
                seg.reading.clone(),
                sc.learning,
                seg.text.clone(),
                seg.cached_candidates.clone(),
            )
        };
        if let Some(list) = cached {
            return list;
        }
        let mut list = if is_multi {
            let focus = self.segments.as_ref().map(|s| s.focus).unwrap_or(0);
            let preceding = self.atok_preceding_text(focus);
            self.build_exact_segment_candidates(&reading, &preceding, learning)
        } else {
            let base = self.input_buf.reading();
            let pending = self.input_buf.pending();
            let mut candidates = self.build_conversion_candidates(
                &reading,
                &base,
                &pending,
                self.config.num_candidates,
                learning,
            );
            let seen: HashSet<&str> = candidates.iter().map(|c| c.text.as_str()).collect();
            if !current_text.is_empty()
                && current_text != reading
                && !seen.contains(current_text.as_str())
            {
                candidates.insert(
                    0,
                    AnnotatedCandidate::new(current_text.clone(), CandidateSource::Model),
                );
            }
            self.to_conversion_candidate_list(candidates, &reading)
        };

        // Ensure the cursor starts on the currently displayed text so 2nd
        // Space advances cleanly to the next candidate.
        if let Some(idx) = list
            .candidates()
            .iter()
            .position(|c| c.text == current_text)
        {
            list.set_cursor(idx);
        }
        if let Some(sc) = &mut self.segments {
            sc.segments[sc.focus].cached_candidates = Some(list.clone());
        }
        list
    }

    /// Build exact-only candidate list for one segment inside a multi-segment
    /// conversion (no prefix-extending learning or dictionary entries).
    pub(super) fn build_exact_segment_candidates(
        &mut self,
        reading: &str,
        preceding_converted: &str,
        learning: LearningLookup,
    ) -> CandidateList {
        let model_cands = self.model_candidates_with_prefix(
            reading,
            preceding_converted,
            self.config.num_candidates,
        );
        let hiragana = reading.to_string();
        let katakana = karukan_engine::hiragana_to_katakana(reading);

        let mut seen = HashSet::new();
        let mut candidates: Vec<AnnotatedCandidate> = Vec::new();

        // 1. Exact learning cache hits (force-inserted so they win over duplicates).
        if learning == LearningLookup::Use
            && let Some(cache) = &self.learning
        {
            for (surface, _) in cache.lookup(reading).into_iter().take(3) {
                seen.insert(surface.clone());
                candidates.push(AnnotatedCandidate::new(surface, CandidateSource::Learning));
            }
        }

        let mut push = |ac: AnnotatedCandidate| {
            if seen.insert(ac.text.clone()) {
                candidates.push(ac);
            }
        };

        // 2. Exact user dictionary matches.
        if let Some(result) = self
            .dicts
            .user
            .as_ref()
            .and_then(|d| d.exact_match_search(reading))
        {
            for cand in result.candidates {
                push(AnnotatedCandidate::new(
                    cand.surface.clone(),
                    CandidateSource::UserDictionary,
                ));
            }
        }

        // 3. Model candidates.
        for text in model_cands {
            push(AnnotatedCandidate::new(text, CandidateSource::Model));
        }

        // 4. Exact system dictionary matches.
        if let Some(result) = self
            .dicts
            .system
            .as_ref()
            .and_then(|d| d.exact_match_search(reading))
        {
            for cand in result.candidates {
                push(AnnotatedCandidate::new(
                    cand.surface.clone(),
                    CandidateSource::Dictionary,
                ));
            }
        }

        // 5. Hiragana / Katakana fallbacks.
        push(AnnotatedCandidate::new(hiragana, CandidateSource::Fallback));
        push(AnnotatedCandidate::new(katakana, CandidateSource::Fallback));

        // 6. Date, version, rewriter (including single-kanji) variants.
        for (variant, description) in self.date_variants(reading) {
            push(
                AnnotatedCandidate::new(variant, CandidateSource::Date)
                    .with_description(description),
            );
        }
        for (variant, description) in self.version_variants(reading) {
            push(
                AnnotatedCandidate::new(variant, CandidateSource::Version)
                    .with_description(description),
            );
        }
        for (variant, description) in self.rewriter_variants(reading) {
            push(
                AnnotatedCandidate::new(variant, CandidateSource::Rewriter)
                    .with_description(description),
            );
        }

        // 7. Back-fill descriptions (same rules as build_conversion_candidates).
        for c in &mut candidates {
            if c.description.is_some() {
                continue;
            }
            let symbol = (c.source == CandidateSource::Fallback)
                .then(|| karukan_engine::symbol_description(&c.text))
                .flatten();
            c.description = symbol
                .or_else(|| super::conversion::width_annotation(&c.text))
                .map(str::to_string);
        }

        self.settle_candidates(
            candidates
                .into_iter()
                .map(|ac| ac.into_candidate(reading))
                .collect(),
        )
    }

    /// Sync `self.state` to `InputState::Conversion` for Stage 1 (preedit
    /// only, candidate popup hidden) and emit UI actions.
    fn render_atok_stage1(&mut self, filter: Option<CandidateSource>) -> EngineResult {
        let Some((reading, list)) = self.segments.as_ref().map(|sc| {
            let seg = &sc.segments[sc.focus];
            let list = seg.cached_candidates.clone().unwrap_or_else(|| {
                CandidateList::new(vec![Candidate {
                    text: seg.text.clone(),
                    reading: Some(seg.reading.clone()),
                    source: seg.source,
                    description: None,
                }])
            });
            (seg.reading.clone(), list)
        }) else {
            return EngineResult::consumed();
        };
        if let Some(sc) = &mut self.segments {
            sc.candidate_list_open = false;
        }
        let preedit = self.build_atok_preedit();
        self.state = InputState::Conversion {
            preedit: preedit.clone(),
            candidates: list.clone(),
            reading: reading.clone(),
            filter,
        };
        let aux_action = if self.config.verbose {
            EngineAction::UpdateAuxText(self.format_aux_conversion_with_page(&reading, Some(&list)))
        } else {
            EngineAction::HideAuxText
        };
        EngineResult::consumed()
            .with_action(EngineAction::UpdatePreedit(preedit))
            .with_action(EngineAction::HideCandidates)
            .with_action(aux_action)
    }

    /// Sync `self.state` to `InputState::Conversion` for Stage 2 (candidate
    /// popup open) and emit UI actions.
    pub(super) fn render_atok_stage2(
        &mut self,
        list: CandidateList,
        filter: Option<CandidateSource>,
    ) -> EngineResult {
        let reading = {
            let Some(sc) = &mut self.segments else {
                return EngineResult::consumed();
            };
            sc.candidate_list_open = true;
            let seg = &mut sc.segments[sc.focus];
            if let Some(sel) = list.selected() {
                seg.text = sel.text.clone();
                seg.source = sel.source;
                seg.learning_reading = if sel.source.is_none_or(|s| s.is_learnable()) {
                    sel.reading.clone().or_else(|| Some(seg.reading.clone()))
                } else {
                    None
                };
            }
            seg.cached_candidates = Some(list.clone());
            seg.reading.clone()
        };
        let preedit = self.build_atok_preedit();
        self.state = InputState::Conversion {
            preedit: preedit.clone(),
            candidates: list.clone(),
            reading: reading.clone(),
            filter,
        };
        let aux_reading = list
            .selected()
            .and_then(|c| c.reading.as_deref())
            .unwrap_or(&reading);
        let aux = self.format_aux_conversion_with_page(aux_reading, Some(&list));
        EngineResult::consumed()
            .with_action(EngineAction::UpdatePreedit(preedit))
            .with_action(EngineAction::ShowCandidates(list))
            .with_action(EngineAction::UpdateAuxText(aux))
    }

    /// Recompute top-1 conversions for segments `start_idx..` using preceding
    /// segments' chosen text as left context.
    fn recompute_segments_from(&mut self, start_idx: usize) {
        let Some((len, learning)) = self
            .segments
            .as_ref()
            .map(|sc| (sc.segments.len(), sc.learning))
        else {
            return;
        };
        for i in start_idx..len {
            let seg_reading = self
                .segments
                .as_ref()
                .map(|sc| sc.segments[i].reading.clone())
                .unwrap_or_default();
            let preceding = self.atok_preceding_text(i);
            let new_seg = self.build_segment_top1(&seg_reading, &preceding, learning, None);
            if let Some(sc) = &mut self.segments {
                sc.segments[i] = new_seg;
            }
        }
    }

    /// Shrink the focused segment by 1 character (min 1 char), pushing the
    /// removed character onto the start of the following segment (creating
    /// one if `focus` is the tail segment).
    fn shrink_focused_segment(&mut self) -> EngineResult {
        let focus = {
            let Some(sc) = &mut self.segments else {
                return EngineResult::consumed();
            };
            let focus = sc.focus;
            let chars: Vec<char> = sc.segments[focus].reading.chars().collect();
            if chars.len() <= 1 {
                return EngineResult::consumed();
            }
            let moved = chars[chars.len() - 1];
            sc.segments[focus].reading = chars[..chars.len() - 1].iter().collect();
            sc.segments[focus].cached_candidates = None;
            if focus + 1 < sc.segments.len() {
                let mut next = String::new();
                next.push(moved);
                next.push_str(&sc.segments[focus + 1].reading);
                sc.segments[focus + 1].reading = next;
                sc.segments[focus + 1].cached_candidates = None;
            } else {
                sc.segments.push(ConversionSegment {
                    reading: moved.to_string(),
                    text: moved.to_string(),
                    source: Some(CandidateSource::Fallback),
                    learning_reading: Some(moved.to_string()),
                    cached_candidates: None,
                });
            }
            focus
        };
        self.recompute_segments_from(focus);
        self.render_atok_stage1(None)
    }

    /// Expand the focused segment by 1 character borrowed from the start of
    /// the following segment (removing the following segment if emptied).
    fn expand_focused_segment(&mut self) -> EngineResult {
        let focus = {
            let Some(sc) = &mut self.segments else {
                return EngineResult::consumed();
            };
            let focus = sc.focus;
            if focus + 1 >= sc.segments.len() {
                return EngineResult::consumed();
            }
            let (moved, rest) = {
                let mut next_chars = sc.segments[focus + 1].reading.chars();
                let Some(moved) = next_chars.next() else {
                    return EngineResult::consumed();
                };
                (moved, next_chars.collect::<String>())
            };
            sc.segments[focus].reading.push(moved);
            sc.segments[focus].cached_candidates = None;
            if rest.is_empty() {
                sc.segments.remove(focus + 1);
            } else {
                sc.segments[focus + 1].reading = rest;
                sc.segments[focus + 1].cached_candidates = None;
            }
            focus
        };
        self.recompute_segments_from(focus);
        self.render_atok_stage1(None)
    }

    /// Move segment focus by `delta` (`-1` or `+1`), clamped to valid range.
    fn move_segment_focus(&mut self, delta: isize) -> EngineResult {
        if let Some(sc) = &mut self.segments {
            let last = sc.segments.len().saturating_sub(1);
            let next = (sc.focus as isize + delta).clamp(0, last as isize) as usize;
            sc.focus = next;
        }
        self.render_atok_stage1(None)
    }

    /// Jump segment focus to `index`, clamped to valid range.
    fn set_segment_focus(&mut self, index: usize) -> EngineResult {
        if let Some(sc) = &mut self.segments {
            sc.focus = index.min(sc.segments.len().saturating_sub(1));
        }
        self.render_atok_stage1(None)
    }

    /// Commit segments `0..=focus` (partial commit / 部分確定). If `focus` is
    /// the last segment, commits everything and returns to `Empty`.
    fn partial_commit_up_to_focus(&mut self) -> EngineResult {
        let is_final = self
            .segments
            .as_ref()
            .is_some_and(|sc| sc.focus + 1 >= sc.segments.len());
        if is_final {
            return self.commit_all_atok_segments();
        }
        let Some(sc) = &mut self.segments else {
            return EngineResult::consumed();
        };
        let drained: Vec<ConversionSegment> = sc.segments.drain(..=sc.focus).collect();
        sc.focus = 0;
        sc.candidate_list_open = false;

        let mut committed_text = String::new();
        let mut committed_reading_chars = 0usize;
        for seg in &drained {
            committed_text.push_str(&seg.text);
            committed_reading_chars += seg.reading.chars().count();
        }
        if let Some((prefix_reading, prefix_text)) = &mut sc.committed_prefix {
            if drained.iter().all(|s| s.learning_reading.is_some()) {
                for seg in &drained {
                    if let Some(learn_reading) = &seg.learning_reading {
                        prefix_reading.push_str(learn_reading);
                        prefix_text.push_str(&seg.text);
                    }
                }
            } else {
                sc.committed_prefix = None;
            }
        }
        for seg in &drained {
            if let Some(learn_reading) = &seg.learning_reading {
                self.record_learning(learn_reading, &seg.text);
            }
        }

        // Advance input buffer and manual chunk breaks past the committed prefix.
        self.input_buf
            .consume_settled_prefix(committed_reading_chars, &self.converters.romaji);
        if !self.chunk_breaks.is_empty() {
            let new_len = self.input_buf.reading().chars().count();
            for b in &mut self.chunk_breaks {
                *b = b.saturating_sub(committed_reading_chars);
            }
            self.chunk_breaks.retain(|&b| b > 0 && b <= new_len);
            self.chunk_breaks.dedup();
        }
        self.append_left_context(&committed_text);

        let mut result = self.render_atok_stage1(None);
        // Commit must precede UpdatePreedit so fcitx5 commits first, resets
        // the input panel, and then renders the remaining segments.
        result
            .actions
            .insert(0, EngineAction::Commit(committed_text));
        result
    }

    /// Record learning for all segments (and the combined utterance when
    /// multiple learnable segments were committed in one session), return
    /// concatenated text, and end the composition (shared by Enter and
    /// focus-out `commit()`).
    pub(super) fn commit_atok_segments_text(&mut self) -> String {
        let Some(sc) = self.segments.take() else {
            return String::new();
        };
        let mut text = String::new();
        for seg in &sc.segments {
            text.push_str(&seg.text);
            if let Some(learn_reading) = &seg.learning_reading {
                self.record_learning(learn_reading, &seg.text);
            }
        }
        if sc.segments.iter().all(|s| s.learning_reading.is_some())
            && let Some((mut full_reading, mut full_text)) = sc.committed_prefix
        {
            let had_prefix = !full_reading.is_empty();
            for seg in &sc.segments {
                if let Some(learn_reading) = &seg.learning_reading {
                    full_reading.push_str(learn_reading);
                    full_text.push_str(&seg.text);
                }
            }
            if (had_prefix || sc.segments.len() > 1)
                && !full_reading.is_empty()
                && !full_text.is_empty()
            {
                self.record_learning(&full_reading, &full_text);
            }
        }
        self.end_composition();
        text
    }

    /// Commit all segments (Enter / Ctrl+M / selecting final segment).
    fn commit_all_atok_segments(&mut self) -> EngineResult {
        if let Some(result) = self.run_selected_command() {
            return result;
        }
        let text = self.commit_atok_segments_text();
        if text.is_empty() {
            return EngineResult::consumed()
                .with_action(EngineAction::HideCandidates)
                .with_action(EngineAction::HideAuxText);
        }
        EngineResult::consumed()
            .with_action(EngineAction::HideCandidates)
            .with_action(EngineAction::HideAuxText)
            .with_action(EngineAction::Commit(text))
    }

    /// Open Stage 2 (if not already open) and apply `op` to the candidate list.
    fn open_or_navigate_atok_candidate(
        &mut self,
        op: impl FnOnce(&mut CandidateList) -> bool,
    ) -> EngineResult {
        let filter = self.state.filter();
        let mut list = if self
            .segments
            .as_ref()
            .is_some_and(|s| s.candidate_list_open)
        {
            self.state
                .candidates()
                .cloned()
                .unwrap_or_else(|| self.ensure_focused_segment_candidates())
        } else {
            self.ensure_focused_segment_candidates()
        };
        if list.is_empty() {
            return EngineResult::consumed();
        }
        op(&mut list);
        self.render_atok_stage2(list, filter)
    }

    /// Select candidate `digit` (1-based) on the current page in ATOK mode.
    /// Advances focus to the next segment when non-final, or commits all
    /// segments immediately when on the final (or only) segment.
    pub(super) fn select_atok_candidate(&mut self, digit: usize) -> EngineResult {
        let mut list = self.ensure_focused_segment_candidates();
        if list.select_on_page(digit).is_none() {
            return EngineResult::consumed();
        }
        let (sel_text, sel_source, sel_reading) = {
            let Some(sel) = list.selected() else {
                return EngineResult::consumed();
            };
            (sel.text.clone(), sel.source, sel.reading.clone())
        };
        // Update state so `run_selected_command()` can inspect the selection.
        if let InputState::Conversion { candidates, .. } = &mut self.state {
            *candidates = list.clone();
        }
        if let Some(result) = self.run_selected_command() {
            return result;
        }
        let next_focus = {
            let Some(sc) = &mut self.segments else {
                return EngineResult::consumed();
            };
            let seg = &mut sc.segments[sc.focus];
            seg.text = sel_text;
            seg.source = sel_source;
            seg.learning_reading = if sel_source.is_none_or(|s| s.is_learnable()) {
                sel_reading.or_else(|| Some(seg.reading.clone()))
            } else {
                None
            };
            seg.cached_candidates = Some(list);
            if sc.focus + 1 < sc.segments.len() {
                sc.focus += 1;
                Some(sc.focus)
            } else {
                None
            }
        };
        match next_focus {
            Some(next) => {
                self.recompute_segments_from(next);
                self.render_atok_stage1(None)
            }
            None => self.commit_all_atok_segments(),
        }
    }

    /// Transliterate only the focused segment (F6–F10 in ATOK conversion).
    fn transliterate_atok_segment(&mut self, form: Transliteration) -> EngineResult {
        let Some((seg_reading, start, end, current_shown)) = self.segments.as_ref().map(|sc| {
            let start: usize = sc.segments[..sc.focus]
                .iter()
                .map(|s| s.reading.chars().count())
                .sum();
            let seg = &sc.segments[sc.focus];
            let end = start + seg.reading.chars().count();
            let shown = sc
                .candidate_list_open
                .then_some(seg.cached_candidates.as_ref())
                .flatten()
                .cloned();
            (seg.reading.clone(), start, end, shown)
        }) else {
            return EngineResult::consumed();
        };
        let keystrokes =
            self.input_buf
                .keystrokes_for_settled_range(&self.converters.romaji, start, end);
        let Some(list) = self.build_transliteration_list(
            &seg_reading,
            &keystrokes,
            form,
            current_shown.as_ref(),
        ) else {
            return EngineResult::consumed();
        };
        self.render_atok_stage2(list, None)
    }

    /// Delete the selected learning candidate for the focused segment and
    /// rebuild its candidate list in place without disturbing other segments.
    fn delete_atok_selected_from_history(&mut self) -> EngineResult {
        let Some(surface) = self
            .state
            .candidates()
            .and_then(|c| c.selected())
            .map(|c| c.text.clone())
        else {
            return EngineResult::consumed();
        };
        let Some((focus, reading, is_multi, learning)) = self.segments.as_ref().map(|sc| {
            (
                sc.focus,
                sc.segments[sc.focus].reading.clone(),
                sc.segments.len() > 1,
                sc.learning,
            )
        }) else {
            return EngineResult::consumed();
        };
        let removed = self
            .learning
            .as_ref()
            .is_some_and(|cache| cache.remove_suggestion(&reading, &surface));
        if !removed {
            return EngineResult::consumed();
        }
        let prev_filter = self.state.filter();
        let prev_cursor = self.state.candidates().map(|c| c.cursor()).unwrap_or(0);

        let mut list = if is_multi {
            let preceding = self.atok_preceding_text(focus);
            self.build_exact_segment_candidates(&reading, &preceding, learning)
        } else {
            let candidates = self.build_conversion_candidates(
                &reading,
                &reading,
                "",
                self.config.num_candidates,
                learning,
            );
            self.to_conversion_candidate_list(candidates, &reading)
        };
        if let Some(sc) = &mut self.segments {
            sc.segments[focus].cached_candidates = None;
        }
        if let Some(source) = prev_filter {
            let result = self.apply_candidate_filter(source);
            if self.state.candidates().is_some_and(|c| !c.is_empty()) {
                return self.open_or_navigate_atok_candidate(|c| {
                    c.set_cursor(prev_cursor);
                    true
                });
            }
            return result;
        }
        if !list.is_empty() {
            list.set_cursor(prev_cursor);
        }
        self.render_atok_stage2(list, None)
    }

    /// Key event dispatcher while an ATOK segmented conversion is active.
    pub(super) fn process_key_atok_conversion(&mut self, key: &KeyEvent) -> EngineResult {
        if key.modifiers.alt_key {
            return EngineResult::not_consumed();
        }
        if let Some(form) = Transliteration::for_key(key, self.config.keymap)
            && self.mode.current() != InputMode::Emoji
        {
            return self.transliterate_atok_segment(form);
        }

        let is_open = self
            .segments
            .as_ref()
            .is_some_and(|s| s.candidate_list_open);

        match key.keysym {
            Keysym::RETURN => self.commit_all_atok_segments(),
            Keysym::KEY_M | Keysym::KEY_M_UPPER if key.modifiers.control_key => {
                self.commit_all_atok_segments()
            }
            Keysym::ESCAPE => {
                self.segments = None;
                self.cancel_conversion()
            }
            // Shift+Left / Shift+Right: move focused segment.
            Keysym::LEFT if key.modifiers.shift_key && !key.modifiers.control_key => {
                self.move_segment_focus(-1)
            }
            Keysym::RIGHT if key.modifiers.shift_key && !key.modifiers.control_key => {
                self.move_segment_focus(1)
            }
            // Bare Left / Right: shrink / expand focused segment.
            Keysym::LEFT if !key.modifiers.control_key => self.shrink_focused_segment(),
            Keysym::RIGHT if !key.modifiers.control_key => self.expand_focused_segment(),
            Keysym::HOME if !key.modifiers.control_key => self.set_segment_focus(0),
            Keysym::END if !key.modifiers.control_key => {
                let last = self
                    .segments
                    .as_ref()
                    .map(|s| s.segments.len().saturating_sub(1))
                    .unwrap_or(0);
                self.set_segment_focus(last)
            }
            // Stage 1 Down = partial commit; Stage 2 Down = next candidate.
            Keysym::DOWN if !is_open => self.partial_commit_up_to_focus(),
            Keysym::DOWN => self.open_or_navigate_atok_candidate(CandidateList::move_next),
            // Space / Tab / Up / Shift+Space / Shift+Tab / PageUp / PageDown.
            Keysym::ISO_LEFT_TAB => self.open_or_navigate_atok_candidate(CandidateList::move_prev),
            Keysym::TAB | Keysym::SPACE if key.modifiers.shift_key => {
                self.open_or_navigate_atok_candidate(CandidateList::move_prev)
            }
            Keysym::SPACE | Keysym::TAB => {
                self.open_or_navigate_atok_candidate(CandidateList::move_next)
            }
            Keysym::UP => self.open_or_navigate_atok_candidate(CandidateList::move_prev),
            Keysym::PAGE_DOWN => self.open_or_navigate_atok_candidate(CandidateList::next_page),
            Keysym::PAGE_UP => self.open_or_navigate_atok_candidate(CandidateList::prev_page),
            // Ctrl+Backspace / Ctrl+Delete: delete learning candidate when open.
            Keysym::DELETE | Keysym::BACKSPACE if key.modifiers.control_key => {
                if is_open && self.selected_is_deletable() {
                    self.delete_atok_selected_from_history()
                } else {
                    EngineResult::consumed()
                }
            }
            Keysym::BACKSPACE => {
                let single_filtered = self.state.filter().is_some()
                    && self
                        .segments
                        .as_ref()
                        .is_some_and(|s| s.segments.len() == 1);
                self.segments = None;
                if single_filtered {
                    self.refine_through_composing(key)
                } else {
                    self.cancel_conversion()
                }
            }
            Keysym::KEY_H | Keysym::KEY_H_UPPER if key.modifiers.control_key => {
                let single_filtered = self.state.filter().is_some()
                    && self
                        .segments
                        .as_ref()
                        .is_some_and(|s| s.segments.len() == 1);
                self.segments = None;
                if single_filtered {
                    self.refine_through_composing(key)
                } else {
                    self.cancel_conversion()
                }
            }
            _ => {
                if key.modifiers.control_key {
                    match key.keysym {
                        // ATOK: Ctrl+K / Ctrl+L shrink / expand focused segment.
                        Keysym::KEY_K | Keysym::KEY_K_UPPER if !key.modifiers.shift_key => {
                            return self.shrink_focused_segment();
                        }
                        Keysym::KEY_L | Keysym::KEY_L_UPPER if !key.modifiers.shift_key => {
                            return self.expand_focused_segment();
                        }
                        // ATOK: Ctrl+N always performs partial commit (Stage 1 & Stage 2).
                        Keysym::KEY_N | Keysym::KEY_N_UPPER => {
                            return self.partial_commit_up_to_focus();
                        }
                        Keysym::KEY_P | Keysym::KEY_P_UPPER => {
                            return self.open_or_navigate_atok_candidate(CandidateList::move_prev);
                        }
                        Keysym::KEY_A | Keysym::KEY_A_UPPER => {
                            return self.set_segment_focus(0);
                        }
                        Keysym::KEY_E | Keysym::KEY_E_UPPER => {
                            let last = self
                                .segments
                                .as_ref()
                                .map(|s| s.segments.len().saturating_sub(1))
                                .unwrap_or(0);
                            return self.set_segment_focus(last);
                        }
                        Keysym::KEY_R | Keysym::KEY_R_UPPER => {
                            return self.cycle_candidate_filter(FilterDirection::Backward);
                        }
                        Keysym::KEY_T | Keysym::KEY_T_UPPER => {
                            return self.cycle_candidate_filter(FilterDirection::Forward);
                        }
                        _ => {}
                    }
                    if let Some(source) = source_for_key(key.keysym) {
                        return self.jump_to_source(source);
                    }
                    if let Some(digit) = key.keysym.digit_value() {
                        return if is_open {
                            self.select_atok_candidate(digit)
                        } else {
                            EngineResult::consumed()
                        };
                    }
                }

                // Bare digits 1..=9 select candidates directly in Stage 2.
                if is_open
                    && !key.modifiers.any()
                    && let Some(digit) = key.keysym.digit_value()
                {
                    return self.select_atok_candidate(digit);
                }

                if key.to_char().is_some() && !key.modifiers.control_key {
                    self.segments = None;
                    return self.refine_through_composing(key);
                }

                EngineResult::consumed()
            }
        }
    }
}
