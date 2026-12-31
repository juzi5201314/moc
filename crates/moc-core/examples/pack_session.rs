//! 显式离线迁移指定的会话树，不执行过期清理。
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [flag, log] = args.as_slice() else {
        return Err("用法：pack_session --apply <主会话日志路径>".into());
    };
    if flag != "--apply" {
        return Err("需要显式指定 --apply".into());
    }
    let saved = moc_core::session::maintenance::pack_tree(Path::new(log))?;
    println!("会话树压缩完成，文件内容减少 {saved} 字节");
    Ok(())
}
