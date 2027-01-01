#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""《機動娼艦ヴィクトワール》(Victoire_iOS) TrollStore .pck 导出、.ipa 重签打包与全项校验工具。

子命令：
1. export-pck  : 调用 Godot 4.3 导出纯净 iOS .pck（不含原盘封包/字体/音频与测试脚本）
2. package     : 注入 <CFBundleExecutable>.pck、过滤垃圾文件、ldid 签名、写入 UNIX 0755 权限并打包 .ipa
                 （同步反写母包 .pck，支持输出干净的 Shell.zip 供 Windows 3 秒热打包）
3. verify-ipa  : 校验 Mach-O arm64、0755 权限、同名 .pck、gdext_rust_init 符号、
                 3 大 TrollStore Entitlements、Info.plist 文件共享、24-bit 无 Alpha 图标与零垃圾文件，
                 生成 reports/ipa_report.json
"""

from __future__ import annotations

import argparse
import json
import os
import plistlib
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_PROJECT_DIR = REPO_ROOT / "project"
DEFAULT_ENTITLEMENTS = REPO_ROOT / "platforms" / "ios" / "Entitlements_TrollStore.plist"
DEFAULT_REPORT = REPO_ROOT / "reports" / "ipa_report.json"

REQUIRED_ENTITLEMENTS = (
    "get-task-allow",
    "com.apple.developer.kernel.increased-memory-limit",
    "com.apple.developer.kernel.extended-virtual-addressing",
)
FORBIDDEN_ENTITLEMENTS = (
    "platform-application",
    "com.apple.private.security.no-container",
    "com.apple.private.security.container-required",
)

JUNK_NAMES = {".ds_store", "thumbs.db", "lcsebody1", "soundpacksevo"}
JUNK_SUFFIXES = (
    ".import",
    ".lst",
    ".ttf",
    ".ypf",
    ".bsa",
    ".pack",
    ".xp3",
    ".ogv",
    ".ogg",
    ".wav",
    ".dll",
    ".exe",
    ".bat",
    ".pdb",
    ".rs",
    ".ipa",
)


def _is_junk_relpath(rel_posix: str) -> bool:
    parts = [p for p in rel_posix.split("/") if p]
    for p in parts:
        pl = p.lower()
        if pl == "__macosx" or pl in JUNK_NAMES:
            return True
    name_l = parts[-1].lower() if parts else ""
    return name_l.endswith(JUNK_SUFFIXES)


def _find_ldid(user_ldid: str | None) -> str | None:
    if user_ldid:
        p = Path(user_ldid)
        if p.is_file():
            return str(p)
        found = shutil.which(user_ldid)
        if found:
            return found
    for cand in (
        shutil.which("ldid"),
        shutil.which("ldid2"),
        r"U:\anti\yz\tools\ldid.exe",
        str(REPO_ROOT / "tools" / "ldid.exe"),
    ):
        if cand and Path(cand).is_file():
            return str(cand)
    return None


def _read_info_plist(app_dir: Path) -> dict[str, Any]:
    plist_path = app_dir / "Info.plist"
    if not plist_path.is_file():
        raise FileNotFoundError(f"未找到 Info.plist: {plist_path}")
    with plist_path.open("rb") as f:
        data = plistlib.load(f)
    if not isinstance(data, dict):
        raise ValueError(f"Info.plist 根节点非字典: {plist_path}")
    return data


def _extract_app_bundle(app_shell: Path, work_dir: Path) -> Path:
    """将 .app 目录或 *_Shell.zip 展开至 work_dir/<Name>.app 并返回路径。"""
    if app_shell.is_dir():
        if app_shell.suffix.lower() == ".app":
            dst = work_dir / app_shell.name
            shutil.copytree(app_shell, dst, symlinks=True)
            return dst
        apps = sorted(app_shell.glob("*.app"))
        if len(apps) == 1:
            dst = work_dir / apps[0].name
            shutil.copytree(apps[0], dst, symlinks=True)
            return dst
        raise FileNotFoundError(f"目录内未找到唯一 .app: {app_shell}")

    if app_shell.is_file() and app_shell.suffix.lower() in (".zip", ".ipa"):
        extract_root = work_dir / "_extracted"
        extract_root.mkdir(parents=True, exist_ok=True)
        with zipfile.ZipFile(app_shell, "r") as zf:
            for info in zf.infolist():
                norm = info.filename.replace("\\", "/")
                if _is_junk_relpath(norm):
                    continue
                target = extract_root / norm
                if info.is_dir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                with zf.open(info, "r") as src, target.open("wb") as dst:
                    shutil.copyfileobj(src, dst)
        candidates = sorted(p for p in extract_root.rglob("*.app") if p.is_dir())
        if not candidates:
            raise FileNotFoundError(f"压缩包中未找到 .app: {app_shell}")
        app_src = candidates[0]
        dst = work_dir / app_src.name
        shutil.move(str(app_src), str(dst))
        return dst

    raise FileNotFoundError(f"无效的 --app-shell 路径: {app_shell}")


def _clean_junk_in_dir(root: Path) -> int:
    removed = 0
    for cur, dirs, files in os.walk(root, topdown=False):
        cur_p = Path(cur)
        for fn in files:
            fp = cur_p / fn
            rel = fp.relative_to(root).as_posix()
            if _is_junk_relpath(rel):
                fp.unlink(missing_ok=True)
                removed += 1
        for dn in dirs:
            dp = cur_p / dn
            if dn == "__MACOSX":
                shutil.rmtree(dp, ignore_errors=True)
                removed += 1
    return removed


def _write_app_zip(app_dir: Path, out_zip: Path, prefix_in_zip: str, exec_name: str) -> int:
    """将 app_dir 写入标准 UNIX 权限 ZIP（可执行文件与 .dylib 强制 0o100755 << 16）。"""
    out_zip.parent.mkdir(parents=True, exist_ok=True)
    file_count = 0
    with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as zf:
        for cur, dirs, files in os.walk(app_dir):
            dirs.sort()
            files.sort()
            cur_p = Path(cur)
            for fn in files:
                fp = cur_p / fn
                rel_in_app = fp.relative_to(app_dir).as_posix()
                if _is_junk_relpath(rel_in_app):
                    continue
                arcname = f"{prefix_in_zip}/{rel_in_app}" if prefix_in_zip else rel_in_app
                zinfo = zipfile.ZipInfo(arcname)
                zinfo.create_system = 3  # UNIX
                zinfo.compress_type = zipfile.ZIP_DEFLATED

                if fp.is_symlink():
                    link_target = os.readlink(fp)
                    zinfo.external_attr = (stat.S_IFLNK | 0o777) << 16
                    zf.writestr(zinfo, link_target.encode("utf-8"))
                else:
                    is_exec = (rel_in_app == exec_name) or rel_in_app.lower().endswith(".dylib")
                    mode = 0o100755 if is_exec else 0o100644
                    zinfo.external_attr = mode << 16
                    zf.writestr(zinfo, fp.read_bytes())
                file_count += 1
    return file_count


def _parse_macho_arches(data: bytes) -> list[str]:
    """解析 Mach-O (Thin / Fat) 头部 CPU 架构列表。"""
    arches: list[str] = []
    if len(data) < 8:
        return arches
    magic_be = struct.unpack(">I", data[:4])[0]
    magic_le = struct.unpack("<I", data[:4])[0]

    def _cpu_name(cputype: int) -> str:
        if cputype == 0x0100000C:
            return "arm64"
        if cputype == 0x01000007:
            return "x86_64"
        if cputype == 0x0000000C:
            return "arm"
        return f"0x{cputype:08x}"

    if magic_le in (0xFEEDFACF, 0xFEEDFACE):
        cputype = struct.unpack("<I", data[4:8])[0]
        arches.append(_cpu_name(cputype))
    elif magic_be in (0xFEEDFACF, 0xFEEDFACE):
        cputype = struct.unpack(">I", data[4:8])[0]
        arches.append(_cpu_name(cputype))
    elif magic_be in (0xCAFEBABE, 0xCAFEBABF):
        nfat = struct.unpack(">I", data[4:8])[0]
        stride = 20 if magic_be == 0xCAFEBABE else 32
        for i in range(min(nfat, 16)):
            off = 8 + i * stride
            if off + 4 <= len(data):
                cputype = struct.unpack(">I", data[off : off + 4])[0]
                arches.append(_cpu_name(cputype))
    return arches


def _extract_embedded_entitlements(exec_bytes: bytes, ldid_bin: str | None) -> tuple[dict[str, Any], str]:
    """优先解析 Mach-O 内嵌 FADE7171 Entitlements Blob，兼容回退 ldid -e。"""
    marker = b"\xfa\xde\x71\x71"
    idx = exec_bytes.rfind(marker)
    if idx != -1 and idx + 8 <= len(exec_bytes):
        blob_len = struct.unpack(">I", exec_bytes[idx + 4 : idx + 8])[0]
        if 8 < blob_len <= len(exec_bytes) - idx:
            xml_bytes = exec_bytes[idx + 8 : idx + blob_len]
            try:
                parsed = plistlib.loads(xml_bytes)
                if isinstance(parsed, dict):
                    return parsed, "macho_blob_0xFADE7171"
            except Exception:
                pass

    for m in re.finditer(rb"<\?xml[\s\S]{0,8192}?</plist>", exec_bytes):
        chunk = m.group(0)
        if b"get-task-allow" in chunk or b"increased-memory-limit" in chunk:
            try:
                parsed = plistlib.loads(chunk)
                if isinstance(parsed, dict):
                    return parsed, "xml_scan"
            except Exception:
                pass

    if ldid_bin:
        with tempfile.NamedTemporaryFile(delete=False) as tf:
            tf.write(exec_bytes)
            tmp_path = Path(tf.name)
        try:
            proc = subprocess.run([ldid_bin, "-e", str(tmp_path)], capture_output=True)
            if proc.returncode == 0 and proc.stdout.strip():
                parsed = plistlib.loads(proc.stdout)
                if isinstance(parsed, dict):
                    return parsed, "ldid_e"
        except Exception:
            pass
        finally:
            tmp_path.unlink(missing_ok=True)

    return {}, "none"


def _check_source_icon_rgb(icon_path: Path) -> tuple[bool, str]:
    """校验工程源图标为严格 1024x1024 24-bit 无 Alpha RGB PNG。"""
    if not icon_path.is_file():
        return False, f"图标不存在: {icon_path}"
    data = icon_path.read_bytes()
    if len(data) < 29 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
        return False, f"非标准 PNG: {icon_path}"
    w, h, bit_depth, color_type = struct.unpack(">IIBB", data[16:26])
    if (w, h) != (1024, 1024) or bit_depth != 8 or color_type != 2:
        return False, f"图标必须为 1024x1024 24-bit RGB 无 Alpha，实际={w}x{h} depth={bit_depth} color_type={color_type}"
    return True, f"1024x1024 24-bit RGB 无 Alpha ({len(data):,} B)"


def cmd_export_pck(args: argparse.Namespace) -> int:
    godot_exe = Path(args.godot).resolve()
    proj_dir = Path(args.project).resolve()
    out_pck = Path(args.output).resolve()
    if not godot_exe.is_file():
        print(f"[FAIL] Godot 可执行文件不存在: {godot_exe}")
        return 1
    if not (proj_dir / "project.godot").is_file():
        print(f"[FAIL] project.godot 不存在: {proj_dir}")
        return 1

    out_pck.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(godot_exe),
        "--headless",
        "--path",
        str(proj_dir),
        "--export-pack",
        args.preset,
        str(out_pck),
    ]
    print(f"[RUN] 导出纯净 PCK: {' '.join(cmd)}")
    proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=180)
    if proc.returncode != 0:
        print(proc.stdout)
        print(proc.stderr)
        print(f"[FAIL] Godot --export-pack 失败 (exit={proc.returncode})")
        return proc.returncode
    if not out_pck.is_file() or out_pck.stat().st_size == 0:
        print(f"[FAIL] 导出的 .pck 缺失或为空: {out_pck}")
        return 1

    print(f"[PASS] 导出 .pck 成功: {out_pck} ({out_pck.stat().st_size:,} bytes)")
    return 0


def cmd_package(args: argparse.Namespace) -> int:
    app_shell = Path(args.app_shell).resolve()
    pck_path = Path(args.pck).resolve()
    out_ipa = Path(args.output).resolve()
    ent_path = Path(args.entitlements).resolve() if args.entitlements else None

    if not pck_path.is_file() or pck_path.stat().st_size == 0:
        print(f"[FAIL] .pck 文件不存在或为空: {pck_path}")
        return 1
    if ent_path and not ent_path.is_file():
        print(f"[FAIL] Entitlements 文件不存在: {ent_path}")
        return 1

    with tempfile.TemporaryDirectory(prefix="victoire_ipa_pkg_") as tmp:
        work_dir = Path(tmp)
        app_dir = _extract_app_bundle(app_shell, work_dir)
        info = _read_info_plist(app_dir)
        # 强制锁死传感器横屏（仅允许左右横屏翻转，彻底杜绝竖屏启动）
        landscape_only = ["UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight"]
        info["UISupportedInterfaceOrientations"] = landscape_only
        info["UISupportedInterfaceOrientations~ipad"] = landscape_only
        with (app_dir / "Info.plist").open("wb") as pf:
            plistlib.dump(info, pf, fmt=plistlib.FMT_XML)
        exec_name = str(info.get("CFBundleExecutable", "")).strip()
        if not exec_name:
            print(f"[FAIL] Info.plist 缺少 CFBundleExecutable: {app_dir / 'Info.plist'}")
            return 1
        exec_file = app_dir / exec_name
        if not exec_file.is_file():
            print(f"[FAIL] 主可执行文件缺失: {exec_file}")
            return 1

        # 清理所有旧 .pck 并强制写入同名 <CFBundleExecutable>.pck（防坑 3）
        for old_pck in list(app_dir.glob("*.pck")):
            old_pck.unlink(missing_ok=True)
        target_pck = app_dir / f"{exec_name}.pck"
        shutil.copy2(pck_path, target_pck)

        # 同步反写母包 .pck，防止本地工作区母包停留在旧版（防坑 24）
        sync_dir: Path | None = None
        if args.sync_app_dir:
            sync_dir = Path(args.sync_app_dir).resolve()
        elif app_shell.is_dir() and app_shell.suffix.lower() == ".app":
            sync_dir = app_shell
        if sync_dir and sync_dir.is_dir():
            for old_pck in list(sync_dir.glob("*.pck")):
                old_pck.unlink(missing_ok=True)
            shutil.copy2(pck_path, sync_dir / f"{exec_name}.pck")
            print(f"[SYNC] 已同步反写母包 PCK -> {sync_dir / f'{exec_name}.pck'}")

        # 强制过滤 .import / .DS_Store / __MACOSX / 原盘资产等垃圾文件（防坑 16）
        removed_junk = _clean_junk_in_dir(app_dir)

        # 使用 ldid 注入 3 大 TrollStore Entitlements 伪签名
        ldid_bin = _find_ldid(args.ldid)
        if ent_path:
            if not ldid_bin:
                print("[FAIL] 未找到 ldid 可执行文件，无法执行 TrollStore 签名")
                return 1
            sign_cmd = [ldid_bin, f"-S{ent_path}", str(exec_file)]
            print(f"[RUN] ldid 签名: {' '.join(sign_cmd)}")
            proc = subprocess.run(sign_cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
            if proc.returncode != 0:
                print(proc.stdout)
                print(proc.stderr)
                print(f"[FAIL] ldid 签名失败 (exit={proc.returncode})")
                return proc.returncode

        # 打包标准 TrollStore .ipa（显式 UNIX 0o100755 << 16 可执行权限位）
        n_ipa = _write_app_zip(app_dir, out_ipa, f"Payload/{app_dir.name}", exec_name)
        print(
            f"[PASS] 已生成 TrollStore IPA: {out_ipa} "
            f"({out_ipa.stat().st_size:,} bytes, files={n_ipa}, removed_junk={removed_junk})"
        )

        # 可选：同步产出纯净 Shell.zip（不含垃圾文件，供 Windows 本地 3 秒热打包）
        if args.shell_zip_out:
            shell_out = Path(args.shell_zip_out).resolve()
            n_sh = _write_app_zip(app_dir, shell_out, app_dir.name, exec_name)
            print(f"[PASS] 已生成纯净母包 Shell.zip: {shell_out} ({shell_out.stat().st_size:,} bytes, files={n_sh})")

    return 0


def cmd_verify_ipa(args: argparse.Namespace) -> int:
    ipa_path = Path(args.ipa).resolve()
    report_path = Path(args.report).resolve()
    if not ipa_path.is_file():
        print(f"[FAIL] IPA 文件不存在: {ipa_path}")
        return 1

    errors: list[str] = []
    warnings: list[str] = []
    report: dict[str, Any] = {
        "ipa_path": str(ipa_path),
        "ipa_size_bytes": ipa_path.stat().st_size,
        "ok": False,
        "checks": {},
        "errors": errors,
        "warnings": warnings,
    }

    with zipfile.ZipFile(ipa_path, "r") as zf:
        infos = zf.infolist()
        names = [i.filename.replace("\\", "/") for i in infos]

        # 1. 查找唯一 Payload/<App>.app/Info.plist
        plist_entries = [n for n in names if re.fullmatch(r"Payload/[^/]+\.app/Info\.plist", n)]
        if len(plist_entries) != 1:
            errors.append(f"Payload/<App>.app/Info.plist 数量异常: {plist_entries}")
        else:
            plist_entry = plist_entries[0]
            app_prefix = plist_entry.rsplit("/", 1)[0]
            plist_data = plistlib.loads(zf.read(plist_entry))
            exec_name = str(plist_data.get("CFBundleExecutable", "")).strip()
            bundle_id = str(plist_data.get("CFBundleIdentifier", "")).strip()
            display_name = str(
                plist_data.get("CFBundleDisplayName", plist_data.get("CFBundleName", ""))
            ).strip()
            min_os = str(plist_data.get("MinimumOSVersion", "")).strip()
            file_sharing = bool(plist_data.get("UIFileSharingEnabled", False))
            open_in_place = bool(plist_data.get("LSSupportsOpeningDocumentsInPlace", False))
            orientations = list(plist_data.get("UISupportedInterfaceOrientations", []))
            orientations_ipad = list(plist_data.get("UISupportedInterfaceOrientations~ipad", []))

            report["app_bundle"] = app_prefix
            report["display_name"] = display_name
            report["bundle_id"] = bundle_id
            report["executable_name"] = exec_name
            report["min_ios_version"] = min_os
            report["ui_file_sharing_enabled"] = file_sharing
            report["ls_supports_opening_documents_in_place"] = open_in_place
            report["supported_orientations"] = orientations

            if not exec_name:
                errors.append("Info.plist 缺少 CFBundleExecutable")
            if not file_sharing or not open_in_place:
                errors.append(
                    f"Info.plist 文件共享未全部开启: UIFileSharingEnabled={file_sharing}, "
                    f"LSSupportsOpeningDocumentsInPlace={open_in_place}"
                )
            allowed_orientations = {"UIInterfaceOrientationLandscapeLeft", "UIInterfaceOrientationLandscapeRight"}
            if not orientations or not set(orientations).issubset(allowed_orientations):
                errors.append(f"Info.plist 屏幕方向必须仅限横屏，实际 UISupportedInterfaceOrientations={orientations}")
            if orientations_ipad and not set(orientations_ipad).issubset(allowed_orientations):
                errors.append(f"Info.plist iPad 屏幕方向必须仅限横屏，实际 UISupportedInterfaceOrientations~ipad={orientations_ipad}")

            # 2. 校验主可执行文件、0o755 权限位、Mach-O arm64、gdext_rust_init 与 Entitlements
            exec_entry = f"{app_prefix}/{exec_name}"
            if exec_entry not in names:
                errors.append(f"缺少主可执行文件: {exec_entry}")
            else:
                zinfo = zf.getinfo(exec_entry)
                unix_mode = (zinfo.external_attr >> 16) & 0o777
                exec_bytes = zf.read(exec_entry)
                arches = _parse_macho_arches(exec_bytes)
                gdext_found = b"gdext_rust_init" in exec_bytes
                ldid_bin = _find_ldid(args.ldid)
                ents, ent_src = _extract_embedded_entitlements(exec_bytes, ldid_bin)

                report["checks"]["executable_unix_mode"] = oct(unix_mode)
                report["checks"]["macho_arches"] = arches
                report["checks"]["gdext_rust_init_present"] = gdext_found
                report["checks"]["entitlements_source"] = ent_src
                report["checks"]["entitlements"] = ents

                if unix_mode != 0o755:
                    errors.append(f"[坑3] 主可执行文件 UNIX 权限必须为 0o755，实际为 {oct(unix_mode)}")
                if "arm64" not in arches:
                    errors.append(f"主可执行文件未检测到 Mach-O arm64 架构，实际={arches}")
                if not gdext_found:
                    errors.append("主可执行文件未检测到 gdext_rust_init 符号（疑似静态库未 -force_load 链接）")
                for req_k in REQUIRED_ENTITLEMENTS:
                    if not bool(ents.get(req_k, False)):
                        errors.append(f"[坑2] 缺失必选 TrollStore Entitlement: {req_k}")
                for bad_k in FORBIDDEN_ENTITLEMENTS:
                    if bad_k in ents:
                        errors.append(f"[坑2] 检测到禁止的私有 Entitlement: {bad_k}")

            # 3. 校验同名 <CFBundleExecutable>.pck
            expected_pck = f"{app_prefix}/{exec_name}.pck"
            all_pcks = [n for n in names if n.startswith(app_prefix + "/") and n.lower().endswith(".pck")]
            report["checks"]["pck_files"] = all_pcks
            if expected_pck not in names:
                errors.append(f"[坑3] 缺少同名主资源包: {expected_pck} (现有: {all_pcks})")
            else:
                pck_size = zf.getinfo(expected_pck).file_size
                report["checks"]["pck_size_bytes"] = pck_size
                if pck_size <= 0:
                    errors.append(f"主资源包为空: {expected_pck}")
            extra_pcks = [p for p in all_pcks if p != expected_pck]
            if extra_pcks:
                errors.append(f"存在多余错名 .pck 文件: {extra_pcks}")

            # 4. 校验应用图标资源存在性及源 24-bit 无 Alpha RGB 图标
            bundle_icons = [
                n
                for n in names
                if n.startswith(app_prefix + "/")
                and (n.endswith("/Assets.car") or "AppIcon" in Path(n).name)
            ]
            report["checks"]["bundle_icon_entries"] = bundle_icons
            if not bundle_icons:
                errors.append("未在 .app 内检测到编译后的图标资源 (Assets.car / AppIcon*.png)")
            source_icon = DEFAULT_PROJECT_DIR / "assets" / "icons" / "app_icon.png"
            if source_icon.is_file():
                ok_icon, msg_icon = _check_source_icon_rgb(source_icon)
                report["checks"]["source_icon_rgb"] = msg_icon
                if not ok_icon:
                    errors.append(f"[坑1] {msg_icon}")

        # 5. 校验零垃圾/零原盘版权资产混入
        junk_found = [n for n in names if _is_junk_relpath(n)]
        report["checks"]["junk_files_found"] = junk_found
        if junk_found:
            errors.append(f"[坑16] IPA 内混入禁止文件 ({len(junk_found)}): {junk_found[:10]}")

        report["checks"]["total_entries"] = len(names)

    report["ok"] = len(errors) == 0
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    if errors:
        for e in errors:
            print(f"[FAIL] {e}")
        print(f"[REPORT] 校验报告已写入: {report_path}")
        return 1

    print(
        f"[PASS] IPA 全项校验通过: exec={report.get('executable_name')} "
        f"arches={report['checks'].get('macho_arches')} "
        f"mode={report['checks'].get('executable_unix_mode')} "
        f"gdext={report['checks'].get('gdext_rust_init_present')} "
        f"pck={report['checks'].get('pck_size_bytes', 0):,}B "
        f"report={report_path}"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="《機動娼艦ヴィクトワール》(Victoire_iOS) TrollStore IPA 打包与校验工具")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_exp = sub.add_parser("export-pck", help="导出 Godot 4.3 纯净 iOS .pck")
    p_exp.add_argument("--godot", required=True, help="Godot 4.3 控制台可执行文件路径")
    p_exp.add_argument("--project", default=str(DEFAULT_PROJECT_DIR), help="Godot 工程目录")
    p_exp.add_argument("--preset", default="iOS", help="导出预设名称")
    p_exp.add_argument("--output", required=True, help="输出 .pck 路径")

    p_pkg = sub.add_parser("package", help="注入 .pck、ldid 签名并生成 TrollStore .ipa")
    p_pkg.add_argument("--app-shell", required=True, help="母包 .app 目录或 *_Shell.zip 路径")
    p_pkg.add_argument("--pck", required=True, help="最新导出的 .pck 路径")
    p_pkg.add_argument("--output", required=True, help="输出 .ipa 路径")
    p_pkg.add_argument("--entitlements", default=str(DEFAULT_ENTITLEMENTS), help="Entitlements plist 路径")
    p_pkg.add_argument("--ldid", default=None, help="ldid 可执行文件路径（可选，自动搜索）")
    p_pkg.add_argument("--sync-app-dir", default=None, help="额外同步反写 .pck 的工作区母包 .app 目录")
    p_pkg.add_argument("--shell-zip-out", default=None, help="可选：同步输出纯净 Shell.zip 路径")

    p_ver = sub.add_parser("verify-ipa", help="全项校验 .ipa 并输出 JSON 报告")
    p_ver.add_argument("--ipa", required=True, help="待校验 .ipa 路径")
    p_ver.add_argument("--report", default=str(DEFAULT_REPORT), help="输出 JSON 报告路径")
    p_ver.add_argument("--ldid", default=None, help="ldid 路径（可选）")

    ns = parser.parse_args()
    if ns.cmd == "export-pck":
        return cmd_export_pck(ns)
    if ns.cmd == "package":
        return cmd_package(ns)
    return cmd_verify_ipa(ns)


if __name__ == "__main__":
    sys.exit(main())
