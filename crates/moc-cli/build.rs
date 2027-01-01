//! Windows 可执行文件图标嵌入：零外部构建依赖，直接从仓库根目录 `assets/icons/moc.ico`
//! 生成标准 Win32 32 位 `.res` 资源文件（`RT_ICON` + `RT_GROUP_ICON`），供 MSVC `lld-link` /
//! `link.exe` 链接进 `moc.exe`；GNU 工具链存在 `windres` 时自动转为 COFF 目标文件。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const LANG_EN_US: u16 = 0x0409;
const MEM_ICON_FLAGS: u16 = 0x1030; // MOVEABLE | PURE | DISCARDABLE

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon_path = manifest_dir.join("../../assets/icons/moc.ico");
    println!("cargo:rerun-if-changed={}", icon_path.display());

    let ico_bytes = fs::read(&icon_path).unwrap_or_else(|error| {
        panic!("读取 Windows 图标 {} 失败：{error}", icon_path.display());
    });
    let res_bytes = build_icon_res(&ico_bytes).unwrap_or_else(|error| {
        panic!("解析 Windows 图标 {} 失败：{error}", icon_path.display());
    });

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("moc.res");
    fs::write(&res_path, res_bytes).expect("写入 moc.res 失败");

    match env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => {
            // MSVC link.exe 与 LLVM lld-link 均原生支持直接链接 .res 资源文件。
            println!("cargo:rustc-link-arg-bin=moc={}", res_path.display());
        }
        Ok("gnu") => {
            let obj_path = out_dir.join("moc.res.o");
            if compile_gnu_coff(&res_path, &obj_path) {
                println!("cargo:rustc-link-arg-bin=moc={}", obj_path.display());
            } else {
                println!("cargo:warning=未找到 windres，跳过 Windows GNU 目标的图标资源嵌入");
            }
        }
        _ => {}
    }
}

fn compile_gnu_coff(res_path: &Path, obj_path: &Path) -> bool {
    for tool in ["windres", "x86_64-w64-mingw32-windres", "llvm-windres"] {
        let ok = Command::new(tool)
            .args(["-i"])
            .arg(res_path)
            .args(["-o"])
            .arg(obj_path)
            .args(["-O", "coff"])
            .status()
            .is_ok_and(|status| status.success());
        if ok {
            return true;
        }
    }
    false
}

/// 将标准 `.ico` 文件打包为 Win32 32 位 `.res` 资源流（含 32 字节空头、`RT_ICON` 与 `RT_GROUP_ICON`）。
fn build_icon_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 {
        return Err("ICO 文件头不足 6 字节".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let icon_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    if reserved != 0 || icon_type != 1 || count == 0 {
        return Err(format!(
            "非法 ICO 头：reserved={reserved}, type={icon_type}, count={count}"
        ));
    }
    let dir_end = 6usize
        .checked_add(usize::from(count) * 16)
        .ok_or_else(|| "ICO 目录长度溢出".to_owned())?;
    if ico.len() < dir_end {
        return Err("ICO 目录项被截断".into());
    }

    let mut res = Vec::with_capacity(ico.len() + usize::from(count) * 48 + 64);
    // Win32 32 位 .res 标志空头（32 字节）：DataSize=0, HeaderSize=32, Type=0xFFFF 0x0000, Name=0xFFFF 0x0000。
    push_res_entry(&mut res, 0, 0, 0, 0, &[]);

    let mut group_data = Vec::with_capacity(6 + usize::from(count) * 14);
    group_data.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group_data.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (icon)
    group_data.extend_from_slice(&count.to_le_bytes()); // idCount

    for index in 0..count {
        let entry_offset = 6 + usize::from(index) * 16;
        let entry = &ico[entry_offset..entry_offset + 16];
        let planes = u16::from_le_bytes([entry[4], entry[5]]);
        let bit_count = u16::from_le_bytes([entry[6], entry[7]]);
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
        let image_offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]);

        let start = usize::try_from(image_offset).map_err(|_| "图标偏移溢出".to_owned())?;
        let len = usize::try_from(bytes_in_res).map_err(|_| "图标大小溢出".to_owned())?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "图标数据区间溢出".to_owned())?;
        if end > ico.len() {
            return Err(format!("第 {} 帧图标数据越界", index + 1));
        }

        let icon_id = index + 1;
        push_res_entry(
            &mut res,
            RT_ICON,
            icon_id,
            MEM_ICON_FLAGS,
            LANG_EN_US,
            &ico[start..end],
        );

        // GRPICONDIRENTRY（14 字节）：保留宽/高/色数/保留字，规范 planes=1，末尾接 16 位资源 ID。
        group_data.extend_from_slice(&entry[0..4]);
        let norm_planes = if planes == 0 { 1 } else { planes };
        group_data.extend_from_slice(&norm_planes.to_le_bytes());
        group_data.extend_from_slice(&bit_count.to_le_bytes());
        group_data.extend_from_slice(&bytes_in_res.to_le_bytes());
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    push_res_entry(
        &mut res,
        RT_GROUP_ICON,
        1,
        MEM_ICON_FLAGS,
        LANG_EN_US,
        &group_data,
    );

    Ok(res)
}

fn push_res_entry(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    memory_flags: u16,
    language_id: u16,
    data: &[u8],
) {
    let data_size = u32::try_from(data.len()).expect("资源字节数不超 u32");
    let header_size: u32 = 32;
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&language_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
