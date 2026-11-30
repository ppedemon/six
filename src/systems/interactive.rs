use std::sync::LazyLock;

use crate::{
    active_session, active_session_and_buffer,
    cmd::{
        Arg, Cmd, EditOp, InsertPoint, InteractiveOp, Motion, MotionMode,
        Operator::{self, Move},
        TxnItem,
    },
    components::{Coords, EditorCtx, YankData},
    systems::{
        commons::curr_line,
        event,
        immediate::delete::delete,
        input::safe_dispatch_txn,
        insert::{DamageEvent, apply_insert_log, broadcast_damage},
        interactive::ExecMode::{Batch, Interactive},
        mode::enter_insert,
        nav::{
            NavError,
            utils::{apply_insert_point, ensure_cursor_inside_line},
        },
    },
};

static OPEN_ABOVE: LazyLock<Vec<TxnItem>> = LazyLock::new(|| {
    let txn = vec![
        Cmd::new(Move(Motion::StartOfLine)).into(),
        EditOp::Enter.into(),
        Cmd::new(Move(Motion::Up)).into(),
    ];
    txn
});

static OPEN_BELOW: LazyLock<Vec<TxnItem>> = LazyLock::new(|| {
    let txn = vec![
        Cmd::new(Move(Motion::EndOfLinePlusOne)).into(),
        EditOp::Enter.into(),
    ];
    txn
});

#[derive(Clone, Copy)]
enum ExecMode {
    Interactive,
    Batch,
}

#[derive(Clone, Copy)]
pub struct InteractiveArgs {
    op: InteractiveOp,
    cmd: Cmd,
    exec_mode: ExecMode,
}

impl InteractiveArgs {
    // Build an interactive command that enters insert mode and waits for input.
    pub fn new(op: InteractiveOp, cmd: Cmd) -> Self {
        Self {
            op,
            cmd,
            exec_mode: Interactive,
        }
    }

    // Build a replayable command that applies the saved insert without waiting.
    pub fn batch(op: InteractiveOp, cmd: Cmd) -> Self {
        Self {
            op,
            cmd,
            exec_mode: Batch,
        }
    }
}

// Run the command's setup, remember it for repetition, then either enter insert
// mode or replay the saved insert as a batch.
pub fn handle_interactive(ctx: &mut EditorCtx, args: InteractiveArgs) {
    let cursor = {
        let (_, buf_view) = active_session!(ctx);
        buf_view.cursor
    };

    if let Err(nav_error) = prelude(ctx, args) {
        event::on_nav_error(&mut ctx.status, nav_error);
        return;
    }

    ctx.repbuf.save_last_cmd(args.cmd);
    let insert_point = insert_point(ctx, args.op, cursor);

    match args.exec_mode {
        ExecMode::Interactive => enter_insert(ctx, insert_point),
        ExecMode::Batch => {
            let reps = args.cmd.reps.unwrap_or(1);
            apply_insert_point(ctx, insert_point);
            apply_last_insert(ctx, args.op, reps, true);
        }
    }
}

// Apply the structural part of the interactive operation before inserting.
fn prelude(ctx: &mut EditorCtx, args: InteractiveArgs) -> Result<(), NavError> {
    match args.op {
        InteractiveOp::EnterInsert(insert_point) => {}
        InteractiveOp::OpenAbove => safe_dispatch_txn(ctx, &OPEN_ABOVE),
        InteractiveOp::OpenBelow => safe_dispatch_txn(ctx, &OPEN_BELOW),
        InteractiveOp::Change => change_prelude(ctx, args)?,
        InteractiveOp::ChangeEol => {
            let mut fake_args = args;
            fake_args.cmd = fake_args
                .cmd
                .arg(Arg::motion(None, None, Motion::EndOfLine));
            change_prelude(ctx, fake_args)?;
        }
    }
    Ok(())
}

// Delete the selected change range and adjust linewise changes so insertion
// starts on a newly opened line in the appropriate place.
fn change_prelude(ctx: &mut EditorCtx, args: InteractiveArgs) -> Result<(), NavError> {
    let (buf_id, row, num_rows) = {
        let (session, buf_view, buffer) = active_session_and_buffer!(ctx);
        (
            session.buf_id,
            buf_view.cursor.row,
            buffer.rope().len_lines(),
        )
    };

    let damage = delete(ctx, args.cmd)?;
    broadcast_damage(ctx, DamageEvent::new(buf_id, damage));

    if let Some(yank_data) = ctx.repbuf.last_yank() {
        match yank_data.mode {
            MotionMode::Linewise => {
                let num_lines = yank_data.num_lines();
                if num_lines < num_rows {
                    if row + num_lines >= num_rows {
                        safe_dispatch_txn(ctx, &OPEN_BELOW)
                    } else {
                        safe_dispatch_txn(ctx, &OPEN_ABOVE)
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

// Finish an interactive insert by applying the saved insert according to the
// operation that started it.
pub fn finish_interactive(ctx: &mut EditorCtx, op: InteractiveOp, reps: usize) {
    apply_last_insert(ctx, op, reps, false);
}

// Choose where insertion begins for operations that reuse the current cursor.
fn insert_point(ctx: &mut EditorCtx, op: InteractiveOp, orig_cursor: Coords) -> InsertPoint {
    match op {
        InteractiveOp::EnterInsert(insert_point) => insert_point,
        InteractiveOp::Change | InteractiveOp::ChangeEol => {
            let (_, buf_view, buffer) = active_session_and_buffer!(mut ctx);
            let cursor = buf_view.cursor;
            if cursor.row < orig_cursor.row {
                InsertPoint::Curr
            } else {
                let line = curr_line(&ctx.config, buffer.rope(), buf_view);
                if cursor.col == line.next_col(cursor.col) {
                    InsertPoint::Last
                } else {
                    InsertPoint::Curr
                }
            }
        }
        _ => InsertPoint::Curr,
    }
}

// Replay the saved insert for this operation, then normalize the cursor when
// running a batch command.
fn apply_last_insert(ctx: &mut EditorCtx, op: InteractiveOp, reps: usize, from_batch: bool) {
    match op {
        InteractiveOp::EnterInsert(_) => {
            let ops = ctx.registers.last_insert().to_vec();
            apply_insert_log(ctx, &ops, reps);
        }
        InteractiveOp::Change | InteractiveOp::ChangeEol => {
            apply_change_insert(ctx, from_batch);
        }
        InteractiveOp::OpenAbove | InteractiveOp::OpenBelow => {
            apply_open_insert(ctx, reps, from_batch)
        }
    }

    if from_batch {
        ensure_cursor_inside_line(ctx);
    }
}

// Replay the first row for batch commands, then apply the saved insert on each
// remaining row at the original block column.
fn apply_change_insert(ctx: &mut EditorCtx, from_batch: bool) {
    let ops = ctx.registers.last_insert().to_vec();
    if from_batch {
        apply_insert_log(ctx, &ops, 1);
        ctx.status.clear_msg(); // Batch change commands don't show delete notifications
    }

    match ctx.repbuf.last_yank() {
        Some(
            yank_data @ YankData {
                mode: MotionMode::Blockwise,
                start,
                ..
            },
        ) => {
            let (_, buf_view) = active_session!(ctx);
            let cursor = buf_view.cursor;
            let rows = yank_data.num_lines();

            if cursor.row != start.row {
                return;
            }

            for _ in 0..rows.saturating_sub(1) {
                safe_dispatch_txn(
                    ctx,
                    &[
                        Cmd::new(Operator::Move(Motion::Down)).into(),
                        // Note: GotoCol is one-based. First col is #1.
                        Cmd::new(Operator::Move(Motion::GotoCol(start.col + 1))).into(),
                    ],
                );
                apply_insert_log(ctx, &ops, 1);
            }

            safe_dispatch_txn(
                ctx,
                &[
                    Cmd::new(Operator::Move(Motion::GotoLine(cursor.row + 1))).into(),
                    Cmd::new(Operator::Move(Motion::GotoCol(cursor.col + 1))).into(),
                ],
            );
        }
        _ => {}
    }
}

// Replay an open-line insert. Batch replay consumes one repetition for the
// initial line opened by the prelude.
fn apply_open_insert(ctx: &mut EditorCtx, reps: usize, from_batch: bool) {
    let len = ctx.registers.last_insert().len();
    let mut new_ops = Vec::with_capacity(len + 1);
    new_ops.push(EditOp::Enter);
    new_ops.extend(ctx.registers.last_insert());
    let mut n = reps;
    if from_batch {
        apply_insert_log(ctx, &new_ops[1..], 1);
        n -= 1;
    }
    apply_insert_log(ctx, &new_ops, n);
}
