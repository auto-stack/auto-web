#!/usr/bin/env python3
"""Build, install, and verify PLAN-832 Man Core/full profiles.

Layout: auto(.exe), optional auto-ui-tool(.exe), sdk/, install-manifest.json.
Preparation happens in a unique marked staging directory. Existing managed
installations are moved to a unique preserved backup before swap; unknown
non-empty directories are never claimed or deleted.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import tomllib

MAN = Path(__file__).resolve().parent.parent
GROUP = MAN.parent
LANG = GROUP / "auto-lang"
UI = GROUP / "auto-ui"
DOWN = GROUP / "auto-down"
WEB = GROUP / "auto-web"
MANIFEST = "install-manifest.json"
ROOT_INPUTS = [
    "stdlib/assembly-providers.json",
    "stdlib/auto/image.at",
    "stdlib/auto/image.rs.at",
    "docs/schema/aura.at",
]
ROOT_INPUT_DIRS = ['stdlib/auto']
SCRUB = {
    "AUTO_LANG_ROOT", "AUTO_MAN_ROOT", "AUTO_UI_ROOT", "AUTO_DOWN_ROOT",
    "AUTO_UI_TOOL_BIN", "AUTO_RUST_WORKSPACE", "AUTO_LANG_CRATE",
    "AUTO_DELIVERY_SOURCE_ROOT", "AUTO_UI_SOURCE_ROOT", "CARGO_TARGET_DIR",
    "RUSTC_WRAPPER", "AUTO_WEB_ROOT",
}


def exe(name: str) -> str:
    return name + (".exe" if os.name == "nt" else "")


# PLAN-036：官方主题包身份（与 auto-ui tools 侧常量同步；版本升级须与
# auto-ui/packages/themes 的 pac/manifest 同步）。
OFFICIAL_THEME_OWNER = "auto-ui"
OFFICIAL_THEME_PACKAGE = "themes"
OFFICIAL_THEME_VERSION = "0.2.0"
OFFICIAL_THEME_SCHEMA = 1


def verify_official_theme_manifest(theme_dir: Path) -> dict:
    """PLAN-036：官方主题包自描述清单核验（staging 换装前具名拒绝坏包）。

    owner/package/version/schema 必须等于官方身份常量；files[] 逐文件存在且
    sha256 相符。源包目录可携带清单外文件（如 README.md——快照纯度是 UI
    发布原语的契约，不在这里强加）；安装后的多件/篡改由 verify() 全树
    hash 对账具名拒绝。任何不符 = RuntimeError（install_payload 事务随后
    保旧回滚，旧安装字节不动）。
    """
    manifest_path = theme_dir / "theme-package.json"
    try:
        doc = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        raise RuntimeError(f"theme manifest unreadable: {manifest_path}: {e}") from e
    if not isinstance(doc, dict):
        raise RuntimeError(f"theme manifest is not an object: {manifest_path}")
    for field, expected in (("owner", OFFICIAL_THEME_OWNER),
                            ("package", OFFICIAL_THEME_PACKAGE),
                            ("version", OFFICIAL_THEME_VERSION)):
        if doc.get(field) != expected:
            raise RuntimeError(
                f"theme manifest field mismatch: {field}={doc.get(field)!r} expected {expected!r}")
    if doc.get("schema") != OFFICIAL_THEME_SCHEMA:
        raise RuntimeError(
            f"theme manifest schema mismatch: {doc.get('schema')!r} expected {OFFICIAL_THEME_SCHEMA}")
    files = doc.get("files")
    if not isinstance(files, list) or not files:
        raise RuntimeError("theme manifest files[] must be a non-empty array")
    for entry in files:
        rel = str(entry.get("path", ""))
        if not rel or rel.startswith("/") or "\\" in rel or ".." in rel:
            raise RuntimeError(f"theme manifest path escape: {rel!r}")
        target = theme_dir / rel
        if not target.is_file():
            raise RuntimeError(f"theme file missing: {rel}")
        actual = sha256(target)
        if actual != entry.get("sha256"):
            raise RuntimeError(
                f"theme file hash mismatch: {rel} expected {entry.get('sha256')} actual {actual}")
    return {"owner": OFFICIAL_THEME_OWNER, "package": OFFICIAL_THEME_PACKAGE,
            "version": OFFICIAL_THEME_VERSION, "files": len(files) + 1}


def run(cmd: list[str], cwd: Path, timeout: int = 7200) -> None:
    env = {k: v for k, v in os.environ.items() if k not in SCRUB}
    proc = subprocess.run(cmd, cwd=str(cwd), env=env, timeout=timeout)
    if proc.returncode:
        raise RuntimeError(f"command failed ({proc.returncode}): {' '.join(cmd)}")


def head(root: Path) -> str:
    return subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def clean_tree(src: Path, dst: Path) -> None:
    def ignore(_dir, names):
        skipped = {name for name in names if name in {".git", "target", "__pycache__", "node_modules"}}
        for name in set(names) - skipped:
            path = Path(_dir) / name
            if path.is_symlink() or path.is_junction():
                raise RuntimeError(f'linked source input is forbidden: {path}')
        return skipped
    shutil.copytree(src, dst, ignore=ignore)


def metadata_package_dirs(profile: str) -> set[Path]:
    manifest = MAN / "core/Cargo.toml" if profile == "core" else MAN / "Cargo.toml"
    cmd = ["cargo", "metadata", "--manifest-path", str(manifest), "--format-version", "1"]
    if profile != "ace-candidate":
        cmd.insert(2, "--locked")
    if profile == "core":
        cmd += ["--no-default-features", "--features", "core"]
    elif profile == "ace-candidate":
        cmd += ["--features", "ace-candidate"]
    metadata = json.loads(subprocess.check_output(cmd, cwd=str(MAN), text=True))
    root_id = next(p["id"] for p in metadata["packages"] if p["name"] == "auto")
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    packages = {p["id"]: p for p in metadata["packages"]}
    seen = set()

    def visit(package_id: str) -> None:
        if package_id in seen:
            return
        seen.add(package_id)
        for dependency in nodes[package_id]["deps"]:
            visit(dependency["pkg"])

    visit(root_id)
    if profile in ("full", "ace-candidate"):
        for name in ("auto", "auto-lang", "auto-man"):
            visit(next(p["id"] for p in packages.values() if p["name"] == name))
    result = set()
    for package_id in seen:
        package = packages[package_id]
        if package.get("source") is None:
            result.add(Path(package["manifest_path"]).parent.resolve())
    return result


def repo_for(path: Path) -> tuple[str, Path]:
    for name, root in (("auto-man", MAN), ("auto-lang", LANG), ("auto-ui", UI), ("auto-down", DOWN), ("auto-web", WEB)):
        try:
            path.relative_to(root)
            return name, root
        except ValueError:
            pass
    raise RuntimeError(f"unregistered path source: {path}")


def rewrite_manifest(path: Path) -> None:
    text = path.read_text(encoding="utf-8")
    text = text.replace("../../../auto-lang/crates/", "../")
    text = text.replace("../../../auto-ui/crates/", "../")
    text = text.replace("../../../auto-web/crates/", "../")
    text = text.replace("../../../auto-down/", "../../auto-down/")
    text = text.replace("../../../auto-lang/experimental/", "../../experimental/")
    path.write_text(text, encoding="utf-8", newline="\n")


def project_missing_optional(manifest: Path, installed: set[str]) -> list[str]:
    import re
    doc = tomllib.load(manifest.open("rb"))
    missing = set()
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        for name, spec in doc.get(section, {}).items():
            if isinstance(spec, dict) and spec.get("optional") and "path" in spec and name not in installed:
                missing.add(name)
    if not missing:
        return []
    text = manifest.read_text(encoding="utf-8")
    edits = []
    for name in sorted(missing):
        pattern = re.compile(rf"^\s*{re.escape(name)}\s*=.*(?:\n|$)", re.MULTILINE)
        text, count = pattern.subn("", text)
        edits.append(f"{manifest.parent.name}:{name}:dep={count}")
        text, count = re.subn(rf'^\s*"dep:{re.escape(name)}"\s*,?\s*(?:\n|$)', "", text, flags=re.MULTILINE)
        edits.append(f"{manifest.parent.name}:{name}:feature_lines={count}")
        for prefix in (f'"dep:{name}", ', f', "dep:{name}"', f'"dep:{name}"'):
            text = text.replace(prefix, "")
        text, count = re.subn(rf',?\s*"{re.escape(name)}/[^"]*",?\s*', "", text)
        edits.append(f"{manifest.parent.name}:{name}:feature={count}")
    manifest.write_text(text, encoding="utf-8", newline="\n")
    return edits


def prune_missing_dev_path_deps(manifest: Path) -> list[str]:
    """Remove [dev-dependencies] path entries whose target crate was not staged into the SDK."""
    import re
    doc = tomllib.load(manifest.open("rb"))
    missing = set()
    for name, spec in doc.get("dev-dependencies", {}).items():
        if isinstance(spec, dict) and "path" in spec and not (manifest.parent / spec["path"]).is_dir():
            missing.add(name)
    for target_spec in doc.get("target", {}).values():
        if isinstance(target_spec, dict):
            for name, spec in target_spec.get("dev-dependencies", {}).items():
                if isinstance(spec, dict) and "path" in spec and not (manifest.parent / spec["path"]).is_dir():
                    missing.add(name)
    if not missing:
        return []
    lines = manifest.read_text(encoding="utf-8").splitlines(keepends=True)
    out = []
    in_dev = False
    edits = []
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("[") and not stripped.startswith("[["):
            in_dev = stripped == "[dev-dependencies]" or (
                stripped.startswith("[target.") and stripped.endswith(".dev-dependencies]")
            )
        if in_dev and any(re.match(rf"^\s*{re.escape(name)}\s*=", line) for name in missing):
            edits.append(f"{manifest.parent.name}:dev:{stripped.split('=', 1)[0].strip()}")
            continue
        out.append(line)
    manifest.write_text("".join(out), encoding="utf-8", newline="\n")
    return edits


def stage_sources(stage: Path, profile: str) -> dict:
    sdk = stage / "sdk"
    sdk.mkdir(parents=True)
    package_dirs = metadata_package_dirs(profile)
    packages = []
    installed = {source.name for source in package_dirs} | {
        tomllib.load((source / "Cargo.toml").open("rb"))["package"]["name"]
        for source in package_dirs if (source / "Cargo.toml").is_file()
    }
    projection_edits = []
    for source in sorted(package_dirs, key=lambda p: p.as_posix()):
        repo, root = repo_for(source)
        rel = source.relative_to(root)
        if repo == "auto-down":
            packages.append({"name": source.name, "source_repo": repo,
                             "source_path": rel.as_posix(), "installed_path": f"auto-down/{rel.as_posix()}"})
            continue
        if rel.parts[0] == "vendor":
            # PLAN-901 vendored snapshot crates (standalone [workspace], no
            # cross-repo deps) enter the metadata graph via auto-test-case;
            # the tree is staged wholesale below — record the mapping and
            # skip the crate projection (D-906-1 root cause on this leg).
            packages.append({"name": source.name, "source_repo": repo,
                             "source_path": rel.as_posix(), "installed_path": rel.as_posix()})
            continue
        if rel.parts[0] == "experimental":
            # PLAN-944 (2026-11-06) made ace-semantics-contract a non-optional
            # path dependency of auto-lang-core; it is a standalone workspace
            # at a non-crates layout. Same treatment as vendored snapshots:
            # record the mapping, stage the tree wholesale below, exclude it
            # from the projected sdk workspace members (fix-989-sdk-staging).
            packages.append({"name": source.name, "source_repo": repo,
                             "source_path": rel.as_posix(), "installed_path": rel.as_posix()})
            continue
        if rel.parts[0] != "crates":
            raise RuntimeError(f"non-crate package input requires explicit mapping: {source}")
        target = sdk / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        clean_tree(source, target)
        manifest = target / "Cargo.toml"
        if manifest.is_file():
            rewrite_manifest(manifest)
            if profile == "core" and source.name == "auto-core":
                text = manifest.read_text(encoding="utf-8")
                manifest.write_text(text.replace('workspace = "../../core"\n', ""),
                                    encoding="utf-8", newline="\n")
        packages.append({"name": source.name, "source_repo": repo,
                         "source_path": rel.as_posix(), "installed_path": rel.as_posix()})
    shared_targets = []
    if profile == "core":
        shared = MAN / "crates/auto"
        clean_tree(shared / "src", sdk / "crates/auto/src")
        shutil.copy2(shared / "build.rs", sdk / "crates/auto/build.rs")
        test_target = sdk / "crates/auto/tests"
        test_target.mkdir(parents=True)
        shared_targets = ["crates/auto/src", "crates/auto/build.rs"]
        core_manifest = tomllib.load((sdk / 'crates/auto-core/Cargo.toml').open('rb'))
        for test in core_manifest.get('test', []):
            target = (sdk / 'crates/auto-core' / test['path']).resolve()
            if not target.is_relative_to(sdk.resolve()):
                raise RuntimeError('Core shared test target escapes SDK')
            relative = target.relative_to(sdk.resolve())
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(MAN / relative, target)
            shared_targets.append(relative.as_posix())
    for manifest in sdk.glob("crates/*/Cargo.toml"):
        projection_edits.extend(project_missing_optional(manifest, installed))
        projection_edits.extend(prune_missing_dev_path_deps(manifest))

    for rel in ROOT_INPUT_DIRS:
        clean_tree(LANG / rel, sdk / rel)
    for rel in ROOT_INPUTS:
        target = sdk / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(LANG / rel, target)
    clean_tree(LANG / "vendor/autodown-test-parser", sdk / "vendor/autodown-test-parser")
    if profile == "ace-candidate":
        clean_tree(LANG / "aac", sdk / "aac")
        clean_tree(LANG / "grammars", sdk / "grammars")
        for rel in sorted({p["installed_path"] for p in packages if p["installed_path"].startswith("experimental/")}):
            clean_tree(LANG / rel, sdk / rel)
        for patch_name in ("iced_widget", "iced_wgpu"):
            src_patch = UI / "crates/patches" / patch_name
            dst_patch = sdk / "crates/patches" / patch_name
            if src_patch.is_dir() and not dst_patch.exists():
                clean_tree(src_patch, dst_patch)
    else:
        for rel in sorted({p["installed_path"] for p in packages if p["installed_path"].startswith("experimental/")}):
            clean_tree(LANG / rel, sdk / rel)
        if profile == "full":
            for patch_name in ("iced_widget", "iced_wgpu"):
                src_patch = UI / "crates/patches" / patch_name
                dst_patch = sdk / "crates/patches" / patch_name
                if src_patch.is_dir() and not dst_patch.exists():
                    clean_tree(src_patch, dst_patch)
    clean_tree(MAN / "crates/autoui-skill", sdk / "crates/autoui-skill")
    lock = MAN / "core/Cargo.lock" if profile == "core" else MAN / "Cargo.lock"
    shutil.copy2(lock, sdk / "Cargo.lock")
    workspace = (MAN / "Cargo.toml").read_text(encoding="utf-8")
    # Web packages inherit these fixed package fields; Man's workspace did not
    # previously need them. They describe the Web producer, not the CLI version.
    members_start = workspace.index("members = [")
    members_end = workspace.index("]\ndefault-members", members_start) + 1
    # Vendored snapshot crates are standalone workspace roots reached by path
    # dependency: never members, always excluded (as the language root does).
    vendored_set = {p["installed_path"] for p in packages
                    if p["installed_path"].startswith(("vendor/", "experimental/"))}
    if profile in ("full", "ace-candidate"):
        vendored_set.add("auto-down")
    vendored = sorted(vendored_set)
    vendor_list = ", ".join(f'"{path}"' for path in vendored)
    member_list = ", ".join(f'"{path}"' for path in sorted({p["installed_path"] for p in packages if p["source_repo"] != "auto-down" and not p["installed_path"].startswith(("vendor/", "experimental/"))}))
    workspace = workspace[:members_start] + f"members = [{member_list}]" + workspace[members_end:]
    if vendored:
        if 'exclude = ["crates/auto-core"]' in workspace:
            workspace = workspace.replace('exclude = ["crates/auto-core"]', f'exclude = ["crates/auto-core", {vendor_list}]', 1)
        else:
            workspace = workspace.replace(f"members = [{member_list}]", f"members = [{member_list}]\nexclude = [{vendor_list}]", 1)
    default_member = "crates/auto-core" if profile == "core" else "crates/auto"
    workspace = workspace.replace('default-members = ["crates/auto"]',
                                  f'default-members = ["{default_member}"]')
    workspace = workspace.replace("../auto-lang/crates/patches/", "crates/patches/")
    workspace = workspace.replace("../auto-ui/crates/patches/", "crates/patches/")
    if profile == "core":
        workspace = workspace.replace('exclude = ["crates/auto-core"]\n', "")
        if vendored:
            workspace = workspace.replace(f'exclude = ["crates/auto-core", {vendor_list}]\n', f'exclude = [{vendor_list}]\n', 1)
        workspace = workspace.split("[patch.crates-io]", 1)[0].rstrip() + "\n"
    workspace += '\n[workspace.package]\nversion = "0.1.0"\nedition = "2021"\nlicense = "MIT"\n'
    if profile in ("full", "ace-candidate"):
        clean_tree(DOWN, sdk / "auto-down")
    (sdk / "Cargo.toml").write_text(workspace, encoding="utf-8", newline="\n")
    run(["cargo", "generate-lockfile"], sdk)
    if profile in ("full", "ace-candidate"):
        for rel in ("packages/blueprints", "packages/widgets"):
            clean_tree(LANG / rel, sdk / rel)
        # PLAN-036：官方主题包随 Full SDK 发行（唯一编辑源 = auto-ui/packages/
        # themes；staging 内先按自描述清单核验身份与逐文件 sha256，坏包具名
        # 拒绝并由事务保旧回滚）。Core 恒不携带主题（verify 另有具名反控）。
        themes_dst = sdk / "packages" / "themes"
        clean_tree(UI / "packages" / "themes", themes_dst)
        verify_official_theme_manifest(themes_dst)
    license_repos = ["auto-lang", "auto-man"] if profile == "core" else ["auto-lang", "auto-man", "auto-ui"]
    if any(p['source_repo'] == 'auto-web' for p in packages):
        license_repos.append('auto-web')
    for repo in license_repos:
        license_root = {"auto-lang": LANG, "auto-man": MAN, "auto-ui": UI, "auto-web": WEB}[repo]
        target = stage / "licenses" / repo
        target.mkdir(parents=True, exist_ok=True)
        shutil.copy2(license_root / "LICENSE", target / "LICENSE")
    root_inputs = ROOT_INPUTS + ROOT_INPUT_DIRS + ["vendor/autodown-test-parser", "crates/autoui-skill"]
    if profile in ("full", "ace-candidate"):
        root_inputs.append("sdk/packages/themes")
    if profile == "ace-candidate":
        root_inputs.extend(["sdk/aac", "sdk/grammars"])
    return {"sdk_layout": "combined-crates", "packages": packages,
            "projection_edits": projection_edits, "shared_targets": shared_targets,
            "root_inputs": root_inputs}


def manifest_files(root: Path, *, ignore_backup_marker: bool = False) -> dict[str, dict]:
    files = {}
    for directory, names, filenames in os.walk(root, followlinks=False):
        names[:] = sorted(name for name in names if name not in {'target', '.git', 'node_modules', '__pycache__'})
        for name in (*names, *filenames):
            path = Path(directory) / name
            if path.is_symlink() or path.is_junction():
                raise RuntimeError(f'linked install input is forbidden: {path}')
        for name in sorted(filenames):
            path = Path(directory) / name
            if path == root / MANIFEST:
                continue
            if ignore_backup_marker and path == root / ".man-backup.marker":
                continue
            files[path.relative_to(root).as_posix()] = {
                "bytes": path.stat().st_size,
                "sha256": sha256(path),
            }
    return files


def verify(root: Path, expected_profile: str | None = None, *, ignore_backup_marker: bool = False) -> dict:
    path = root / MANIFEST
    if not path.is_file():
        raise RuntimeError(f"missing {MANIFEST}: {root}")
    doc = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(doc, dict) or doc.get("schema") != "man-install/1":
        raise RuntimeError(f"unsupported install manifest schema: {doc.get('schema') if isinstance(doc, dict) else None!r}")
    profile = doc.get("profile")
    if profile not in ("core", "full", "ace-candidate"):
        raise RuntimeError(f"unsupported install profile: {profile!r}")
    if expected_profile and profile != expected_profile:
        raise RuntimeError(f"profile mismatch: {profile} != {expected_profile}")
    actual = manifest_files(root, ignore_backup_marker=ignore_backup_marker)
    expected = doc["files"]
    if actual != expected:
        missing = sorted(set(expected) - set(actual))
        extra = sorted(set(actual) - set(expected))
        changed = sorted(k for k in set(actual) & set(expected) if actual[k] != expected[k])
        raise RuntimeError(f"install content mismatch: missing={missing}, extra={extra}, changed={changed}")
    if profile == "core":
        forbidden = [p for p in actual if p.startswith("sdk/crates/auto-ui")
                     or p.startswith("sdk/crates/auto-lang/") or p.startswith("sdk/crates/shell-pack")
                     or p.startswith("licenses/auto-ui/") or p == "sdk/crates/auto/Cargo.toml"
                     or p.startswith("sdk/packages/themes")
                     or p == exe("auto-ui-tool")]
        if forbidden:
            raise RuntimeError(f"UI source/tool in Core install: {forbidden}")
        for required in (exe("auto"), "sdk/crates/auto-core/Cargo.toml",
                         "sdk/crates/auto/src/main.rs", "sdk/crates/auto/build.rs"):
            if required not in actual:
                raise RuntimeError(f"Core required input missing: {required}")
        owners = {"auto-man", "auto-lang"}
        if any(p.startswith('sdk/crates/auto-web/') for p in actual):
            owners.add('auto-web')
            if 'licenses/auto-web/LICENSE' not in actual:
                raise RuntimeError('Web source license missing')
        if set(doc["sources"]) != owners:
            raise RuntimeError(f"Core source identity differs from actual owners {owners}: {doc['sources']}")
    else:
        for required in (exe("auto"), exe("auto-ui-tool"), "sdk/crates/auto-ui-tools/Cargo.toml",
                         "sdk/packages/themes/theme-package.json"):
            if required not in actual:
                raise RuntimeError(f"full profile required input missing: {required}")
        owners = {'auto-man', 'auto-lang', 'auto-ui', 'auto-down'}
        if 'sdk/crates/auto-web/Cargo.toml' in actual:
            owners.add('auto-web')
            if 'licenses/auto-web/LICENSE' not in actual:
                raise RuntimeError('Web source license missing')
        if set(doc['sources']) != owners:
            raise RuntimeError(f'full source identity differs from actual owners {owners}')
        if profile == "ace-candidate":
            if "sdk/crates/core/Cargo.toml" not in actual:
                raise RuntimeError("ace-candidate required input missing: sdk/crates/core/Cargo.toml")
            cand = doc.get("ace_candidate")
            if not isinstance(cand, dict):
                raise RuntimeError("ace-candidate manifest missing ace_candidate identity block")
            for bin_key, bin_name in (("auto_sha256", exe("auto")), ("auto_ui_tool_sha256", exe("auto-ui-tool"))):
                if cand.get(bin_key) != actual[bin_name]["sha256"]:
                    raise RuntimeError(f"ace-candidate {bin_key} mismatch against {bin_name}")
    return {"profile": profile, "files": len(actual), "sources": doc["sources"]}


def unique_sibling(root: Path, kind: str) -> Path:
    return root.with_name(f".{root.name}.man-{kind}-{os.getpid()}-{time.time_ns()}")


def process_alive(pid: int) -> bool | None:
    if os.name == "nt":
        import ctypes
        ctypes.set_last_error(0)
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        handle = kernel.OpenProcess(0x1000, False, pid)
        if handle:
            kernel.CloseHandle(handle)
            return True
        error = ctypes.get_last_error()
        if error == 87:
            return False
        return None
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return None


def recover_stale_staging(root: Path) -> None:
    for candidate in root.parent.glob(f".{root.name}.man-staging-*"):
        marker = candidate / ".man-staging.marker"
        if not marker.is_file():
            continue
        try:
            owner = json.loads(marker.read_text(encoding="utf-8"))
            pid = int(owner["pid"])
            if owner.get("schema") != "man-staging/1":
                continue
        except (ValueError, TypeError, KeyError, json.JSONDecodeError):
            continue
        alive = process_alive(pid)
        if alive is False:
            shutil.rmtree(candidate)
        elif alive is None:
            print(f"man-install: owner liveness unknown for pid {pid}; preserving staging {candidate}",
                  file=sys.stderr)


def load_candidate_bundle(candidate_dir: Path) -> dict:
    import re
    manifest_path = candidate_dir / "ace-candidate.json"
    if not manifest_path.is_file():
        raise RuntimeError(f"missing ace-candidate.json in {candidate_dir}")
    try:
        doc = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise RuntimeError(f"invalid ace-candidate.json: {exc}") from exc
    if not isinstance(doc, dict) or doc.get("format") != 1:
        raise RuntimeError(f"unsupported ace-candidate.json format: {doc.get('format') if isinstance(doc, dict) else None!r}")
    artifacts = doc.get("artifacts")
    if not isinstance(artifacts, dict):
        raise RuntimeError("ace-candidate.json missing artifacts map")
    for required in (exe("auto"), exe("auto-ui-tool")):
        digest = artifacts.get(required)
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise RuntimeError(f"ace-candidate.json missing valid digest for {required}")
        bin_path = candidate_dir / required
        if not bin_path.is_file() or bin_path.stat().st_size == 0:
            raise RuntimeError(f"candidate binary missing or empty: {bin_path}")
    for name, digest in artifacts.items():
        if not isinstance(digest, str) or not re.fullmatch(r"[0-9a-f]{64}", digest):
            raise RuntimeError(f"ace-candidate.json invalid digest for {name}")
        art_path = candidate_dir / name
        if not art_path.is_file():
            raise RuntimeError(f"candidate artifact missing: {art_path}")
    return {
        "manifest_sha256": sha256(manifest_path),
        "plan": doc.get("plan"),
        "artifacts": artifacts,
    }


def install(
    profile: str,
    install_root: Path,
    fail_point: str | None,
    skip_build: bool,
    candidate_dir: Path | None = None,
    ac_runtime_dir: Path | None = None,
) -> dict:
    if candidate_dir is not None and profile != "ace-candidate":
        raise RuntimeError("--candidate-dir is only supported with --profile ace-candidate")
    if ac_runtime_dir is not None and profile != "ace-candidate":
        raise RuntimeError("--ac-runtime-dir is only supported with --profile ace-candidate")

    def prepare(stage):
        candidate_meta = None
        if candidate_dir is not None:
            candidate_meta = load_candidate_bundle(candidate_dir)
        elif not skip_build:
            if profile == "core":
                run(["cargo", "build", "--locked", "--manifest-path", "core/Cargo.toml",
                     "-p", "auto", "--no-default-features", "--features", "core"], MAN)
            elif profile == "ace-candidate":
                run(["cargo", "build", "--locked", "-p", "auto", "--bin", "auto",
                     "--features", "ace-candidate"], MAN)
                run(["cargo", "build", "--locked", "-p", "auto-ui-tools", "--bin", "auto-ui-tool",
                     "--features", "ace-vue"], UI)
            else:
                run(["cargo", "build", "--locked", "-p", "auto"], MAN)
                run(["cargo", "build", "--locked", "-p", "auto-ui-tools"], UI)
        sources = {"auto-man": head(MAN), "auto-lang": head(LANG)}
        if profile in ("full", "ace-candidate"):
            sources.update({"auto-ui": head(UI), "auto-down": head(DOWN)})
        source_receipt = stage_sources(stage, profile)
        if any(p['source_repo'] == 'auto-web' for p in source_receipt['packages']):
            sources['auto-web'] = head(WEB)
        if candidate_dir is not None:
            auto_bin = candidate_dir / exe("auto")
            ui_bin = candidate_dir / exe("auto-ui-tool")
            desktop_bin = candidate_dir / exe("ui-desktop")
        else:
            binary_root = MAN / "core/target/debug" if profile == "core" else MAN / "target/debug"
            auto_bin = binary_root / exe("auto")
            ui_bin = UI / "target/debug" / exe("auto-ui-tool")
            desktop_bin = None
        if profile == "ace-candidate":
            # Verify prebuilt binaries carry the required candidate/lane markers
            # even when `--skip-build` or `--candidate-dir` is passed so
            # non-candidate binaries cannot be stamped as `ace-candidate`.
            if b"ace.exec/unsupported-command" not in auto_bin.read_bytes():
                raise RuntimeError(f"{auto_bin} was not built with --features ace-candidate")
            if b"ace.vue-lane-unsupported" not in ui_bin.read_bytes():
                raise RuntimeError(f"{ui_bin} was not built with --features ace-vue")
        shutil.copy2(auto_bin, stage / exe("auto"))
        if profile in ("full", "ace-candidate"):
            shutil.copy2(ui_bin, stage / exe("auto-ui-tool"))
            if desktop_bin is not None and desktop_bin.is_file():
                shutil.copy2(desktop_bin, stage / exe("ui-desktop"))
        ac_runtimes = {}
        if ac_runtime_dir is not None:
            rt_dst = stage / "sdk" / "runtimes" / "ac"
            rt_dst.mkdir(parents=True, exist_ok=True)
            for lib_name in ("ac_text_runtime.lib", "ace_collections_runtime.lib"):
                src_lib = ac_runtime_dir / lib_name
                if not src_lib.is_file() or src_lib.stat().st_size == 0:
                    raise RuntimeError(f"missing or empty AC runtime library: {src_lib}")
                shutil.copy2(src_lib, rt_dst / lib_name)
                ac_runtimes[lib_name] = sha256(rt_dst / lib_name)
        files = manifest_files(stage)
        doc = {
            "schema": "man-install/1", "profile": profile, "sources": sources,
            "source_closure": source_receipt,
            "files": files,
        }
        if profile == "ace-candidate":
            cand_block = {
                "auto_features": ["ace-candidate"],
                "ui_tool_features": ["ace-vue"],
                "auto_sha256": files[exe("auto")]["sha256"],
                "auto_ui_tool_sha256": files[exe("auto-ui-tool")]["sha256"],
                "supported_targets": ["av", "ac", "a2r", "a2py", "a2c-emit", "vue-ts"],
                "deferred_targets": ["godot", "tscn", "jet", "ark"],
                "build_tools": ["cargo", "rustc", "rust-lld", "cmake", "ninja"],
                "runtime_dependencies": [
                    "msvc-crt",
                    "python3 (optional: a2py)",
                    "ac_text_runtime.lib + ace_collections_runtime.lib (ac source-build)",
                ],
            }
            if exe("ui-desktop") in files:
                cand_block["ui_desktop_sha256"] = files[exe("ui-desktop")]["sha256"]
            if candidate_meta is not None:
                cand_block["candidate_manifest_sha256"] = candidate_meta["manifest_sha256"]
                cand_block["candidate_plan"] = candidate_meta["plan"]
                cand_block["candidate_artifacts_blake3"] = candidate_meta["artifacts"]
            if ac_runtimes:
                cand_block["ac_runtimes_sha256"] = ac_runtimes
            doc["ace_candidate"] = cand_block
        (stage / MANIFEST).write_text(json.dumps(doc, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return install_payload(install_root, prepare, lambda path: verify(path, profile), fail_point,
                           verify_existing=verify)


def rollback(install_root: Path, backup_root: Path | None = None) -> dict:
    root = install_root.resolve()
    if backup_root is not None:
        backup = backup_root.resolve()
    else:
        backups = sorted(
            (p for p in root.parent.glob(f".{root.name}.man-backup-*") if p.is_dir()),
            key=lambda p: p.stat().st_mtime_ns,
            reverse=True,
        )
        if not backups:
            raise RuntimeError(f"no backup available for rollback: {root}")
        backup = backups[0]
    if not backup.is_dir():
        raise RuntimeError(f"rollback backup directory missing: {backup}")
    # Verify backup integrity BEFORE touching the current installation.
    verify(backup, ignore_backup_marker=True)
    prev = None
    swapped = False
    try:
        if root.exists():
            prev = unique_sibling(root, "rollback-prev")
            os.replace(root, prev)
        os.replace(backup, root)
        swapped = True
        (root / ".man-backup.marker").unlink(missing_ok=True)
        result = verify(root)
        result.update({
            "install_root": str(root),
            "restored_from": str(backup),
            "previous_root": str(prev) if prev else None,
        })
        return result
    except Exception:
        if swapped and root.exists() and not backup.exists():
            os.replace(root, backup)
        if prev and prev.exists() and not root.exists():
            os.replace(prev, root)
        raise


def install_payload(install_root: Path, prepare, verify_payload, fail_point=None, *, verify_existing=None) -> dict:
    """Man-owned admission/staging/swap/recovery, also consumed by Web's tool artifact.

    Callbacks supply the domain payload and its strict receipt validation; the
    transaction and live/unknown staging-owner policy have exactly one source.
    """
    root = install_root.resolve()
    root.parent.mkdir(parents=True, exist_ok=True)
    if root.exists() and any(root.iterdir()):
        if not (root / MANIFEST).is_file():
            raise RuntimeError(f"refusing non-empty unmanaged install root: {root}")
        (verify_existing or verify_payload)(root)
    recover_stale_staging(root)
    stage = unique_sibling(root, "staging")
    backup = None
    swapped = False
    try:
        stage.mkdir()
        (stage / ".man-staging.marker").write_text(
            json.dumps({"schema": "man-staging/1", "pid": os.getpid()}) + "\n", encoding="utf-8")
        if fail_point == "prepare":
            raise RuntimeError("injected prepare failure")
        prepare(stage)
        verify_payload(stage)
        if fail_point == "verify":
            raise RuntimeError("injected verify failure")
        if root.exists():
            backup = unique_sibling(root, "backup")
            os.replace(root, backup)
            (backup / ".man-backup.marker").write_text("PLAN-832 preserved previous install\n", encoding="utf-8")
        if fail_point == "swap":
            raise RuntimeError("injected swap failure")
        os.replace(stage, root)
        swapped = True
        result = verify_payload(root)
        result.update({"install_root": str(root), "backup_root": str(backup) if backup else None,
                       "manifest": str(root / MANIFEST)})
        return result
    except Exception:
        # A post-swap failure must also restore the old usable installation.
        # Preserve the failed new payload for diagnosis, rather than deleting it.
        if swapped and root.exists():
            failed = unique_sibling(root, "failed")
            os.replace(root, failed)
        if backup and backup.exists() and not root.exists():
            (backup / ".man-backup.marker").unlink(missing_ok=True)
            os.replace(backup, root)
        if stage.exists() and (stage / ".man-staging.marker").is_file():
            shutil.rmtree(stage)
        raise


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    install_parser = sub.add_parser("install")
    install_parser.add_argument("--profile", choices=("core", "full", "ace-candidate"), required=True)
    install_parser.add_argument("--install-root", type=Path, required=True)
    install_parser.add_argument("--fail-point", choices=("prepare", "verify", "swap"))
    install_parser.add_argument("--skip-build", action="store_true")
    install_parser.add_argument("--candidate-dir", type=Path)
    install_parser.add_argument("--ac-runtime-dir", type=Path)
    rollback_parser = sub.add_parser("rollback")
    rollback_parser.add_argument("--install-root", type=Path, required=True)
    rollback_parser.add_argument("--backup-root", type=Path)
    verify_parser = sub.add_parser("verify")
    verify_parser.add_argument("--install-root", type=Path, required=True)
    verify_parser.add_argument("--profile", choices=("core", "full", "ace-candidate"))
    args = parser.parse_args(argv)
    try:
        if args.command == "install":
            result = install(
                args.profile,
                args.install_root,
                args.fail_point,
                args.skip_build,
                args.candidate_dir.resolve() if args.candidate_dir else None,
                args.ac_runtime_dir.resolve() if args.ac_runtime_dir else None,
            )
        elif args.command == "rollback":
            result = rollback(
                args.install_root,
                args.backup_root.resolve() if args.backup_root else None,
            )
        else:
            result = verify(args.install_root.resolve(), args.profile)
        print(json.dumps(result, ensure_ascii=False, sort_keys=True))
        return 0
    except Exception as exc:
        print(f"man-install: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
