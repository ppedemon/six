use crate::{
    cmd::Cmd,
    components::EditorCtx,
    systems::{event, nav::interpret},
};

pub fn yank(ctx: &mut EditorCtx, cmd: Cmd) {
    let (yank_data, reg_data) = match interpret(ctx, cmd) {
        Ok(result) => result,
        Err(nav_error) => {
            event::on_nav_error(&mut ctx.status, nav_error);
            return;
        }
    };

    event::on_yank(&mut ctx.status, yank_data);
    ctx.registers.record_yank(cmd.reg, reg_data);
    ctx.repbuf.save_last_yank(yank_data);
}
