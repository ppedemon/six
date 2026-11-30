use crate::{
    active_session, active_session_and_buffer,
    cmd::{Arg, Cmd, ImmediateOp, Motion, Operator},
    components::{EditorCtx, Register},
    systems::{
        event,
        immediate::{
            delete::delete,
            replace::replace,
            undo::{undo, undo_line},
        },
        input::safe_dispatch_cmd,
        insert::{Damage, DamageEvent, broadcast_damage},
        interactive::{InteractiveArgs, handle_interactive},
        nav::utils::ensure_cursor_inside_line,
    },
};

pub mod delete;
mod delete_char;
mod join;
mod paste;
mod replace;
mod undo;
mod yank;

use delete_char::{backspace, delete_char};
use join::join;
use paste::{PasteMode, paste};
pub use undo::BufReport;
use yank::yank;

#[derive(Clone, Copy)]
pub struct ImmediateArgs {
    op: ImmediateOp,
    cmd: Cmd,
}

impl ImmediateArgs {
    pub fn new(op: ImmediateOp, cmd: Cmd) -> Self {
        Self { op, cmd }
    }
}

// -----------------------------------------------------------------------
// Rules for immediate updates
// Every immediate update must follow this sequence:
//
//  1. Update registers if required
//  2. Mutate the buffer's rope if required
//  3. Patch the active session's buffer view
//  4. Update cursor position
//  5. Compute and return the damage
// -----------------------------------------------------------------------

pub fn handle_immediate(ctx: &mut EditorCtx, args: ImmediateArgs) {
    if updates_registers(args.op) && is_readonly(args.cmd.reg) {
        return;
    }

    if is_repeatable(args.op) {
        ctx.repbuf.save_last_cmd(args.cmd);
    }

    let damage = match args.op {
        ImmediateOp::DeleteChar => {
            let damage = delete_char(ctx, args.cmd.reg, args.cmd.reps.unwrap_or(1));
            ensure_cursor_inside_line(ctx);
            damage
        }
        ImmediateOp::Backspace => backspace(ctx, args.cmd.reg, args.cmd.reps.unwrap_or(1)),
        ImmediateOp::Join => join(ctx, args.cmd.reps.unwrap_or(1)),
        ImmediateOp::Yank => {
            yank(ctx, args.cmd);
            Damage::Intact
        }
        ImmediateOp::YankLine => {
            let mut fake_args = args;
            fake_args.cmd = fake_args.cmd.arg(Arg::motion(None, None, Motion::Line));
            yank(ctx, fake_args.cmd);
            Damage::Intact
        }
        ImmediateOp::Paste => paste(ctx, args.cmd, PasteMode::After),
        ImmediateOp::PasteBefore => paste(ctx, args.cmd, PasteMode::Before),
        ImmediateOp::Delete => safe_delete(ctx, args.cmd),
        ImmediateOp::DeleteEol => {
            let mut fake_args = args;
            fake_args.cmd = fake_args
                .cmd
                .arg(Arg::motion(None, None, Motion::EndOfLine));
            safe_delete(ctx, fake_args.cmd)
        }
        ImmediateOp::RepeatLast => {
            if let Some(cmd) = ctx.repbuf.last_cmd() {
                let reps = args.cmd.reps.or(cmd.reps);
                repeat_last(ctx, cmd, reps)
            }
            // cmd will take care of the damage
            Damage::Intact
        }
        ImmediateOp::Replace(c) => replace(ctx, c, args.cmd.reps.unwrap_or(1)),
        ImmediateOp::Undo => undo(ctx, args.cmd),
        ImmediateOp::UndoLine => undo_line(ctx),
    };

    if args.cmd.op != Operator::Immediate(ImmediateOp::Undo)
        && args.cmd.op != Operator::Immediate(ImmediateOp::UndoLine)
    {
        let (_, _, buffer) = active_session_and_buffer!(mut ctx);
        buffer.commit_undo_txn();
    }

    let (session, _) = active_session!(ctx);
    let damage_evt = DamageEvent::new(session.buf_id, damage);
    broadcast_damage(ctx, damage_evt);
}

fn safe_delete(ctx: &mut EditorCtx, cmd: Cmd) -> Damage {
    delete(ctx, cmd).unwrap_or_else(|nav_error| {
        event::on_nav_error(&mut ctx.status, nav_error);
        Damage::Intact
    })
}

fn repeat_last(ctx: &mut EditorCtx, cmd: Cmd, reps: Option<usize>) {
    let new_cmd = cmd.reps(reps);
    match cmd.op {
        Operator::Interactive(op) => {
            let args = InteractiveArgs::batch(op, new_cmd);
            handle_interactive(ctx, args);
        }
        _ => safe_dispatch_cmd(ctx, new_cmd),
    }
}

// -----------------------------------------------------------------------
// Auxiliary stuff from now on
// -----------------------------------------------------------------------
fn is_readonly(reg: Option<Register>) -> bool {
    reg.is_some_and(|reg| reg.is_readonly())
}

fn is_repeatable(op: ImmediateOp) -> bool {
    match op {
        ImmediateOp::Yank
        | ImmediateOp::YankLine
        | ImmediateOp::RepeatLast
        | ImmediateOp::Undo
        | ImmediateOp::UndoLine => false,
        _ => true,
    }
}

fn updates_registers(op: ImmediateOp) -> bool {
    match op {
        ImmediateOp::Join
        | ImmediateOp::Paste
        | ImmediateOp::PasteBefore
        | ImmediateOp::RepeatLast
        | ImmediateOp::Replace(_)
        | ImmediateOp::Undo
        | ImmediateOp::UndoLine => false,
        _ => true,
    }
}
