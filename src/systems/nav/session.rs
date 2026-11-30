use ropey::Rope;
use thiserror::Error;

use super::{
    buffer,
    rules::{InsertNav, NavRules, NormalNav},
};
use crate::{
    active_session_and_buffer,
    cmd::{Cmd, Motion},
    components::{
        Buffer, BufferView, Config, EditorCtx, ExMode, Focus, LastSearch, Mode, Viewport,
    },
    systems::{commons::char_idx_to_coords, mode::enter_ex},
};

pub struct NavArgs {
    motion: Motion,
    cmd: Cmd,
}

impl NavArgs {
    pub fn new(motion: Motion, cmd: Cmd) -> Self {
        Self { motion, cmd }
    }
}

#[derive(Debug, Error)]
pub enum NavError {
    #[error("Interactive motion")]
    Interactive,

    #[error("Can't use viewport motions as arguments")]
    ViewportArg,

    #[error("Char not found: {c}")]
    CharNotFound { c: char },

    #[error("Pattern not found: {pat}")]
    PatNotFound { pat: String },
}

pub fn handle_nav(ctx: &mut EditorCtx, nav_args: NavArgs) -> Result<(), NavError> {
    match ctx.editor.focus {
        Focus::Ex => {
            handle_ex_nav(ctx, nav_args);
            Ok(())
        }
        Focus::Session => handle_session_nav(ctx, nav_args),
    }
}

fn handle_ex_nav(ctx: &mut EditorCtx, args: NavArgs) {
    let reps = args.cmd.reps.unwrap_or(1);
    let buf_view = &mut ctx.ex_buffer_view;

    match args.motion {
        Motion::Left => {
            if buf_view.cursor.col > 1 {
                buffer::move_left::<InsertNav>(&ctx.config, ctx.ex_session.rope(), buf_view, reps);
            }
        }
        Motion::Right => {
            buffer::move_right::<InsertNav>(&ctx.config, &ctx.ex_session.rope(), buf_view, reps);
        }
        _ => {}
    }
}

fn handle_session_nav(ctx: &mut EditorCtx, args: NavArgs) -> Result<(), NavError> {
    let config = &ctx.config;
    let (session, _, buffer) = active_session_and_buffer!(mut ctx);

    match session.mode {
        Mode::Insert => {
            session.insert_log.poison();
            buffer.commit_undo_txn();
            session_nav::<InsertNav>(ctx, args)
        }
        Mode::Normal => session_nav::<NormalNav>(ctx, args),
    }
}

const PAGE_SCROLL_MARGIN: u16 = 3;

fn session_nav<R: NavRules>(ctx: &mut EditorCtx, args: NavArgs) -> Result<(), NavError> {
    let config = &ctx.config;
    let (session, buf_view, buffer) = active_session_and_buffer!(mut ctx);
    let last_search = &mut ctx.last_search;
    let viewport = &mut session.viewport;

    let reps = args.cmd.reps.unwrap_or(1);
    let rope = buffer.rope();

    buf_view.overshot = false;

    match args.motion {
        Motion::Up => buffer::move_up::<R>(config, rope, buf_view, reps),
        Motion::Down => buffer::move_down::<R>(config, rope, buf_view, reps),
        Motion::Left => buffer::move_left::<R>(config, rope, buf_view, reps),
        Motion::Right => {
            let overshot = buffer::move_right::<R>(config, rope, buf_view, reps);
            buf_view.overshot = overshot;
        }
        Motion::PageUp => {
            let pg_size = viewport.pg_size(PAGE_SCROLL_MARGIN);
            buffer::page_up::<R>(config, rope, buf_view, reps, pg_size);
            viewport.scroll_to_row(buf_view.cursor.row);
        }
        Motion::PageDown => {
            let pg_size = viewport.pg_size(PAGE_SCROLL_MARGIN);
            buffer::page_down::<R>(config, rope, buf_view, reps, pg_size);
            viewport.scroll_to_row(buf_view.cursor.row);
        }
        Motion::GotoCol(col) => buffer::goto_col::<R>(config, rope, buf_view, col),
        Motion::NextBigWord => {
            let overshot = buffer::next_big_word(config, rope, buf_view, reps);
            buf_view.overshot = overshot;
        }
        Motion::NextSubWord => {
            let overshot = buffer::next_sub_word(config, rope, buf_view, reps);
            buf_view.overshot = overshot;
        }
        Motion::PrevBigWord => buffer::prev_big_word(config, rope, buf_view, reps),
        Motion::PrevSubWord => buffer::prev_sub_word(config, rope, buf_view, reps),
        Motion::EndBigWord => {
            let overshot = buffer::end_big_word(config, rope, buf_view, reps);
            buf_view.overshot = overshot;
        }
        Motion::EndSubWord => {
            let overshot = buffer::end_sub_word(config, rope, buf_view, reps);
            buf_view.overshot = overshot;
        }
        Motion::FindNextChar(c) => {
            last_search.save_char_search(args.motion);
            buffer::find_char_forward(config, rope, buf_view, c, reps)?
        }
        Motion::FindPrevChar(c) => {
            last_search.save_char_search(args.motion);
            buffer::find_char_backward(config, rope, buf_view, c, reps)?
        }
        Motion::TillNextChar(c) => {
            last_search.save_char_search(args.motion);
            buffer::till_char_forward(config, rope, buf_view, c, reps, false)?
        }
        Motion::TillPrevChar(c) => {
            last_search.save_char_search(args.motion);
            buffer::till_char_backward(config, rope, buf_view, c, reps, false)?
        }
        Motion::RepeatForward => repeat_forward(config, rope, &last_search, buf_view, reps)?,
        Motion::RepeatBackward => repeat_backward(config, rope, last_search, buf_view, reps)?,

        Motion::FirstNonBlankInLine => buffer::line_first_non_blank::<R>(config, rope, buf_view),
        Motion::StartOfLine => buffer::start_of_line::<R>(config, rope, buf_view),
        Motion::EndOfLine => buffer::end_of_line::<R>(config, rope, buf_view, reps),
        Motion::EndOfLinePlusOne => buffer::end_of_line::<InsertNav>(config, rope, buf_view, 1),

        Motion::FirstNonBlankInFile => buffer::file_first_non_blank::<R>(config, rope, buf_view),
        Motion::StartOfFile => buffer::start_of_file::<R>(config, rope, buf_view),
        Motion::EndOfFile => buffer::end_of_file::<R>(config, rope, buf_view),

        Motion::GotoLine(line) => goto_line::<R>(config, rope, viewport, buf_view, line),
        Motion::GotoMark(c) => goto_mark::<R>(config, buffer, viewport, buf_view, c),
        Motion::ExactGotoMark(c) => exact_goto_mark::<R>(config, buffer, viewport, buf_view, c),

        Motion::Line => line::<R>(buffer, buf_view, reps),

        Motion::ExSearchForward => ex_search(ctx, args.cmd, ExMode::SearchForward),
        Motion::ExSearchBackward => ex_search(ctx, args.cmd, ExMode::SearchBackward),
        Motion::ImmSearchForward(_) => {}
        Motion::ImmSearchBackward(_) => {}
    }

    Ok(())
}

// On startup, move cursor to the first non-blank character of the active session
pub fn init_cursor_pos(ctx: &mut EditorCtx) {
    let (session, buf_view) = ctx.sessions.get_mut(&ctx.editor.session_id).unwrap();
    let buffer = ctx.buffers.get(&session.buf_id).unwrap();
    buffer::file_first_non_blank::<NormalNav>(&ctx.config, buffer.rope(), buf_view);
}

fn repeat_forward(
    config: &Config,
    rope: &Rope,
    last_search: &LastSearch,
    buf_view: &mut BufferView,
    reps: usize,
) -> Result<(), NavError> {
    if let Some(&m) = last_search.last_char_search().as_ref() {
        match m {
            Motion::FindNextChar(c) => buffer::find_char_forward(config, rope, buf_view, c, reps),
            Motion::FindPrevChar(c) => buffer::find_char_backward(config, rope, buf_view, c, reps),
            Motion::TillNextChar(c) => {
                buffer::till_char_forward(config, rope, buf_view, c, reps, true)
            }
            Motion::TillPrevChar(c) => {
                buffer::till_char_backward(config, rope, buf_view, c, reps, true)
            }
            _ => Ok(()),
        }
    } else {
        Ok(())
    }
}

fn repeat_backward(
    config: &Config,
    rope: &Rope,
    last_search: &LastSearch,
    buf_view: &mut BufferView,
    reps: usize,
) -> Result<(), NavError> {
    if let Some(&m) = last_search.last_char_search().as_ref() {
        match m {
            Motion::FindNextChar(c) => buffer::find_char_backward(config, rope, buf_view, c, reps),
            Motion::FindPrevChar(c) => buffer::find_char_forward(config, rope, buf_view, c, reps),
            Motion::TillNextChar(c) => {
                buffer::till_char_backward(config, rope, buf_view, c, reps, true)
            }
            Motion::TillPrevChar(c) => {
                buffer::till_char_forward(config, rope, buf_view, c, reps, true)
            }
            _ => Ok(()),
        }
    } else {
        Ok(())
    }
}

pub fn line<R: NavRules>(buffer: &Buffer, buf_view: &mut BufferView, reps: usize) {
    let max_row = buffer.rope().len_lines().saturating_sub(1);
    buf_view.cursor.row = (buf_view.cursor.row + reps.saturating_sub(1)).min(max_row);
}

// Line is zero-based
pub fn goto_line<R: NavRules>(
    config: &Config,
    rope: &Rope,
    viewport: &mut Viewport,
    buf_view: &mut BufferView,
    line: usize,
) {
    let old_line = buf_view.cursor.row;
    buffer::goto_line::<R>(config, rope, buf_view, line);

    let h = viewport.area.height.saturating_div(2) as usize;
    let scroll_start = viewport.scroll.row;
    let scroll_end = viewport.scroll.row + viewport.area.height as usize;

    if buf_view.cursor.row + h <= scroll_start
        || buf_view.cursor.row.saturating_sub(h) >= scroll_end
    {
        viewport.scroll.row = buf_view.cursor.row.saturating_sub(h).min(
            rope.len_lines()
                .saturating_sub(viewport.area.height as usize),
        );
    }
}

pub fn goto_mark<R: NavRules>(
    config: &Config,
    buffer: &Buffer,
    viewport: &mut Viewport,
    buf_view: &mut BufferView,
    mark: char,
) {
    if let Some(char_idx) = buffer.marks().read(mark) {
        let coord = char_idx_to_coords(config, buffer.rope(), buf_view, char_idx);
        goto_line::<R>(config, buffer.rope(), viewport, buf_view, coord.row + 1); // goto_line counts from 1
    }
}

pub fn exact_goto_mark<R: NavRules>(
    config: &Config,
    buffer: &Buffer,
    viewport: &mut Viewport,
    buf_view: &mut BufferView,
    mark: char,
) {
    if let Some(char_idx) = buffer.marks().read(mark) {
        let coord = char_idx_to_coords(config, buffer.rope(), buf_view, char_idx);
        goto_line::<R>(config, buffer.rope(), viewport, buf_view, coord.row + 1); // goto_line counts from 1
        buffer::goto_col::<R>(config, buffer.rope(), buf_view, coord.col + 1); // Ditto columns
    }
}

pub fn ex_search(ctx: &mut EditorCtx, cmd: Cmd, ex_mode: ExMode) {
    ctx.last_search.save_cmd_if_unset(cmd);
    enter_ex(ctx, ex_mode, cmd);
}
