#!/usr/bin/env python3
"""Release version resolver, strict validator, and channel router for ChronoKeep CI/CD.

Pure Python 3 standard library implementation (zero third-party dependencies).
Enforces strict `vX.Y.Z-beta.N` (N >= 1) formatting for Beta pre-releases,
`vX.Y.Z` formatting for Stable releases, and strict isolation between the
`beta` and `main` branches.
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import re
import sys
from typing import Any


STABLE_RE = re.compile(
    r"^v?(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)$"
)
BETA_RE = re.compile(
    r"^v?(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)\.(?P<patch>0|[1-9]\d*)-beta\.(?P<beta>[1-9]\d*)$"
)
COMP_PREFIX_RE = re.compile(r"^(?P<comp>gui|daemon|bridge)-(?P<rest>.+)$")
COMP_SUFFIX_RE = re.compile(r"^(?P<rest>.+)-(?P<comp>gui|daemon|bridge)$")
CARGO_VERSION_RE = re.compile(r'(?m)^version\s*=\s*"([^"]+)"')

VALID_COMPONENTS = ("all", "gui", "daemon", "bridge")

BETA_NOTES_BANNER = (
    "> ⚠️ **PRÉ-LANÇAMENTO (BETA)** — Esta é uma versão de testes públicos do canal Beta. "
    "Para recebê-la automaticamente no aplicativo, ative o canal **Beta** em "
    "**Configurações → Atualizações de Componentes**."
)


class ValidationError(ValueError):
    """Raised when a release tag, version, branch, or trigger violates policy."""


@dataclass(frozen=True)
class ReleaseResolution:
    channel: str
    target_branch: str
    is_prerelease: bool
    component: str
    release_tag: str
    component_version: str
    release_title: str
    notes_banner: str


def _split_component_affix(raw_tag: str) -> tuple[str | None, str, str | None]:
    """Extracts an optional component prefix or suffix from a tag.

    Returns (component, core_version_part, affix_kind) where affix_kind is
    'prefix', 'suffix', or None. Raises ValidationError if both prefix and
    suffix are present.
    """
    prefix_match = COMP_PREFIX_RE.match(raw_tag)
    suffix_match = COMP_SUFFIX_RE.match(raw_tag)

    if prefix_match and suffix_match:
        raise ValidationError(
            f"Tag inválida '{raw_tag}': não combine prefixo e sufixo de componente simultaneamente."
        )
    if prefix_match:
        return prefix_match.group("comp"), prefix_match.group("rest"), "prefix"
    if suffix_match:
        return suffix_match.group("comp"), suffix_match.group("rest"), "suffix"
    return None, raw_tag, None


def parse_semver_tag(raw_tag: str) -> dict[str, Any]:
    """Parses and strictly validates a stable (`vX.Y.Z`) or beta (`vX.Y.Z-beta.N`) tag.

    Supports optional component prefix (`daemon-v1.1.0-beta.2`) or suffix
    (`v1.1.0-beta.2-daemon`). Rejects any non-beta pre-release (`-rc.1`,
    `-alpha.1`, `-beta.0`, `-beta.01`, `-beta`) or malformed version.
    """
    if not isinstance(raw_tag, str) or not raw_tag.strip():
        raise ValidationError(
            "Tag ou versão vazia. Use o padrão vX.Y.Z (estável) ou vX.Y.Z-beta.N com N >= 1 (beta)."
        )

    cleaned = raw_tag.strip()
    component, ver_part, _ = _split_component_affix(cleaned)

    beta_match = BETA_RE.match(ver_part)
    if beta_match:
        major = int(beta_match.group("major"))
        minor = int(beta_match.group("minor"))
        patch = int(beta_match.group("patch"))
        beta = int(beta_match.group("beta"))
        version_core = f"{major}.{minor}.{patch}"
        canonical_version = f"v{version_core}-beta.{beta}"
        return {
            "major": major,
            "minor": minor,
            "patch": patch,
            "beta": beta,
            "component": component,
            "version_core": version_core,
            "canonical_version": canonical_version,
        }

    stable_match = STABLE_RE.match(ver_part)
    if stable_match:
        major = int(stable_match.group("major"))
        minor = int(stable_match.group("minor"))
        patch = int(stable_match.group("patch"))
        version_core = f"{major}.{minor}.{patch}"
        canonical_version = f"v{version_core}"
        return {
            "major": major,
            "minor": minor,
            "patch": patch,
            "beta": None,
            "component": component,
            "version_core": version_core,
            "canonical_version": canonical_version,
        }

    raise ValidationError(
        f"Versão/tag inválida '{raw_tag}'. Padrão aceito: vX.Y.Z (estável) ou "
        "vX.Y.Z-beta.N com N >= 1 (beta), com componente opcional (-gui, -daemon, -bridge)."
    )


def bump_stable_version(current_ver: str) -> str:
    """Auto-increments patch version for a stable release (`vX.Y.Z` -> `vX.Y.(Z+1)`)."""
    parsed = parse_semver_tag(current_ver)
    return f"v{parsed['major']}.{parsed['minor']}.{parsed['patch'] + 1}"


def bump_beta_version(current_ver: str) -> str:
    """Auto-increments version for a Beta pre-release.

    - If current_ver is already `X.Y.Z-beta.N`, returns `vX.Y.Z-beta.(N+1)`.
    - If current_ver is stable `X.Y.Z`, returns `vX.Y.(Z+1)-beta.1`.
    """
    parsed = parse_semver_tag(current_ver)
    if parsed["beta"] is not None:
        return f"v{parsed['major']}.{parsed['minor']}.{parsed['patch']}-beta.{parsed['beta'] + 1}"
    return f"v{parsed['major']}.{parsed['minor']}.{parsed['patch'] + 1}-beta.1"


def _format_release_title(component: str, component_version: str, is_beta: bool) -> str:
    if component == "bridge":
        base = f"ChronoKeep DLL {component_version}"
    elif component == "daemon":
        base = f"ChronoKeep Daemon {component_version}"
    elif component == "gui":
        base = f"ChronoKeep GUI {component_version}"
    else:
        base = f"ChronoKeep {component_version}"
    return f"{base} (Beta)" if is_beta else base


def _get_current_component_version(
    component: str,
    manifest: dict[str, Any] | None,
    cargo_versions: dict[str, str],
) -> str:
    manifest_comps = manifest.get("components", {}) if isinstance(manifest, dict) else {}
    if not isinstance(manifest_comps, dict):
        manifest_comps = {}

    if component == "bridge":
        comp_obj = manifest_comps.get("bridge_dll") or manifest_comps.get("bridge")
        if isinstance(comp_obj, dict) and comp_obj.get("version"):
            return str(comp_obj["version"])
        return cargo_versions.get("bridge") or cargo_versions.get("bridge_dll") or "v1.0.0"

    if component == "daemon":
        comp_obj = manifest_comps.get("daemon")
        if isinstance(comp_obj, dict) and comp_obj.get("version"):
            return str(comp_obj["version"])
        return cargo_versions.get("daemon") or "v1.0.0"

    if component == "gui":
        comp_obj = manifest_comps.get("gui")
        if isinstance(comp_obj, dict) and comp_obj.get("version"):
            return str(comp_obj["version"])
        return cargo_versions.get("gui") or "v1.0.0"

    # component == "all"
    if isinstance(manifest, dict) and manifest.get("release_version"):
        rel_ver = str(manifest["release_version"]).strip()
        if rel_ver:
            return rel_ver
    return cargo_versions.get("gui") or "v1.0.0"


def _build_explicit_release_tag(
    raw_input_tag: str,
    component: str,
    component_version: str,
) -> str:
    cleaned = raw_input_tag.strip()
    tag_comp, _, affix_kind = _split_component_affix(cleaned)
    if tag_comp is not None:
        if affix_kind == "prefix":
            return f"{tag_comp}-{component_version}"
        return f"{component_version}-{tag_comp}"
    if component == "all":
        return component_version
    return f"{component_version}-{component}"


def resolve_release(
    event_name: str,
    ref: str,
    ref_name: str,
    input_component: str,
    input_tag: str,
    manifest: dict[str, Any] | None,
    cargo_versions: dict[str, str],
    containing_branches: list[str] | None = None,
) -> ReleaseResolution:
    """Resolves release channel, target branch, prerelease flag, tag, and title."""
    ev = (event_name or "").strip()
    ref_str = (ref or "").strip()
    ref_short = (ref_name or "").strip()
    in_comp = (input_component or "").strip().lower() or "all"
    in_tag = (input_tag or "").strip()

    if in_comp not in VALID_COMPONENTS:
        raise ValidationError(
            f"Componente inválido '{input_component}'. Valores aceitos: {', '.join(VALID_COMPONENTS)}."
        )

    if ev == "workflow_dispatch":
        if ref_short == "beta":
            channel = "beta"
            target_branch = "beta"
            is_prerelease = True
            if in_tag and in_tag.lower() != "latest":
                parsed = parse_semver_tag(in_tag)
                if parsed["beta"] is None:
                    raise ValidationError(
                        f"Tag '{in_tag}' rejeitada na branch 'beta': versões estáveis não podem "
                        "ser publicadas pelo canal Beta. Use o padrão estrito vX.Y.Z-beta.N (N >= 1)."
                    )
                tag_comp = parsed["component"]
                if tag_comp is not None:
                    if in_comp != "all" and tag_comp != in_comp:
                        raise ValidationError(
                            f"Conflito de componente: input_component='{in_comp}' diverge da tag '{in_tag}' ('{tag_comp}')."
                        )
                    component = tag_comp
                else:
                    component = in_comp
                component_version = parsed["canonical_version"]
                release_tag = _build_explicit_release_tag(in_tag, component, component_version)
            else:
                component = in_comp
                cur = _get_current_component_version(component, manifest, cargo_versions)
                component_version = bump_beta_version(cur)
                release_tag = (
                    component_version if component == "all" else f"{component_version}-{component}"
                )

        elif ref_short == "main":
            channel = "stable"
            target_branch = "main"
            is_prerelease = False
            if in_tag and in_tag.lower() != "latest":
                parsed = parse_semver_tag(in_tag)
                if parsed["beta"] is not None:
                    raise ValidationError(
                        f"Releases BETA ('{in_tag}') são proibidas a partir da branch 'main'. "
                        "Promova o código e dispare a release BETA a partir da branch 'beta'."
                    )
                tag_comp = parsed["component"]
                if tag_comp is not None:
                    if in_comp != "all" and tag_comp != in_comp:
                        raise ValidationError(
                            f"Conflito de componente: input_component='{in_comp}' diverge da tag '{in_tag}' ('{tag_comp}')."
                        )
                    component = tag_comp
                else:
                    component = in_comp
                component_version = parsed["canonical_version"]
                release_tag = _build_explicit_release_tag(in_tag, component, component_version)
            else:
                component = in_comp
                cur = _get_current_component_version(component, manifest, cargo_versions)
                component_version = bump_stable_version(cur)
                release_tag = (
                    component_version if component == "all" else f"{component_version}-{component}"
                )

        else:
            raise ValidationError(
                f"Disparo manual (workflow_dispatch) não permitido na branch '{ref_short}'. "
                "Dispare a partir da branch 'beta' (para pré-releases BETA) ou 'main' (para releases estáveis)."
            )

    elif ev == "push":
        if not ref_str.startswith("refs/tags/"):
            raise ValidationError(
                f"Evento push inesperado com ref '{ref_str}': apenas refs/tags/* é suportado."
            )
        tag_name = ref_short or ref_str[len("refs/tags/") :]
        parsed = parse_semver_tag(tag_name)
        component = parsed["component"] or "all"
        component_version = parsed["canonical_version"]
        release_tag = tag_name

        if parsed["beta"] is not None:
            channel = "beta"
            target_branch = "beta"
            is_prerelease = True
            if containing_branches is not None:
                norm_branches = [b.strip() for b in containing_branches if b and b.strip()]
                if "origin/beta" not in norm_branches and "beta" not in norm_branches:
                    raise ValidationError(
                        f"Tag Beta '{tag_name}' rejeitada: o commit alvo não pertence à branch 'beta' "
                        f"(branches contendo HEAD: {norm_branches})."
                    )
        else:
            channel = "stable"
            target_branch = "main"
            is_prerelease = False
            if containing_branches is not None:
                norm_branches = [b.strip() for b in containing_branches if b and b.strip()]
                if "origin/main" not in norm_branches and "main" not in norm_branches:
                    raise ValidationError(
                        f"Tag estável '{tag_name}' rejeitada: o commit alvo não pertence à branch 'main' "
                        f"(branches contendo HEAD: {norm_branches})."
                    )
    else:
        raise ValidationError(
            f"Evento '{ev}' não suportado pelo resolvedor de release. Esperado: workflow_dispatch ou push."
        )

    release_title = _format_release_title(component, component_version, is_prerelease)
    notes_banner = BETA_NOTES_BANNER if is_prerelease else ""

    return ReleaseResolution(
        channel=channel,
        target_branch=target_branch,
        is_prerelease=is_prerelease,
        component=component,
        release_tag=release_tag,
        component_version=component_version,
        release_title=release_title,
        notes_banner=notes_banner,
    )


def _read_cargo_version(cargo_toml_path: Path, default: str = "v1.0.0") -> str:
    if not cargo_toml_path.is_file():
        return default
    try:
        content = cargo_toml_path.read_text(encoding="utf-8")
    except OSError:
        return default
    match = CARGO_VERSION_RE.search(content)
    if not match:
        return default
    ver = match.group(1).strip()
    return ver if ver.startswith("v") else f"v{ver}"


def _load_cargo_versions(repo_root: Path) -> dict[str, str]:
    return {
        "gui": _read_cargo_version(repo_root / "crates" / "cr-gui" / "Cargo.toml"),
        "daemon": _read_cargo_version(repo_root / "crates" / "cr-service" / "Cargo.toml"),
        "bridge": _read_cargo_version(repo_root / "crates" / "cr-bridge-dll" / "Cargo.toml"),
    }


def _load_manifest(manifest_path: Path) -> dict[str, Any] | None:
    if not manifest_path.is_file():
        return None
    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8-sig"))
        return data if isinstance(data, dict) else None
    except (OSError, json.JSONDecodeError):
        return None


def _configure_stdio_utf8() -> None:
    for stream in (sys.stdout, sys.stderr):
        reconfigure = getattr(stream, "reconfigure", None)
        if callable(reconfigure):
            try:
                reconfigure(encoding="utf-8", errors="replace")
            except (AttributeError, ValueError, OSError):
                pass


def main(argv: list[str] | None = None) -> int:
    _configure_stdio_utf8()
    parser = argparse.ArgumentParser(
        description="ChronoKeep release version validator and channel resolver."
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    resolve_parser = subparsers.add_parser(
        "resolve", help="Resolve channel, version, tag, and target branch."
    )
    resolve_parser.add_argument("--event-name", required=True)
    resolve_parser.add_argument("--ref", default="")
    resolve_parser.add_argument("--ref-name", default="")
    resolve_parser.add_argument("--input-component", default="all")
    resolve_parser.add_argument("--input-tag", default="")
    resolve_parser.add_argument("--manifest", default="versions.json")
    resolve_parser.add_argument("--repo-root", default=".")
    resolve_parser.add_argument("--containing-branches", default=None)
    resolve_parser.add_argument("--github-env", default=None)
    resolve_parser.add_argument("--notes-banner-file", default=None)
    resolve_parser.add_argument("--json", action="store_true", dest="as_json")

    args = parser.parse_args(argv)

    if args.command == "resolve":
        repo_root = Path(args.repo_root)
        manifest_path = Path(args.manifest)
        if not manifest_path.is_absolute():
            candidate = repo_root / manifest_path
            if candidate.exists() or not manifest_path.exists():
                manifest_path = candidate

        manifest = _load_manifest(manifest_path)
        cargo_versions = _load_cargo_versions(repo_root)

        containing_branches: list[str] | None = None
        if args.containing_branches is not None:
            containing_branches = [
                b.strip() for b in args.containing_branches.split(",") if b.strip()
            ]

        try:
            resolution = resolve_release(
                event_name=args.event_name,
                ref=args.ref,
                ref_name=args.ref_name,
                input_component=args.input_component,
                input_tag=args.input_tag,
                manifest=manifest,
                cargo_versions=cargo_versions,
                containing_branches=containing_branches,
            )
        except ValidationError as exc:
            print(f"ERROR: {exc}", file=sys.stderr)
            return 1

        if args.github_env:
            env_lines = [
                f"RELEASE_CHANNEL={resolution.channel}",
                f"TARGET_BRANCH={resolution.target_branch}",
                f"IS_PRERELEASE={'true' if resolution.is_prerelease else 'false'}",
                f"TARGET_COMPONENT={resolution.component}",
                f"RELEASE_TAG={resolution.release_tag}",
                f"COMPONENT_VER={resolution.component_version}",
                f"RELEASE_TITLE={resolution.release_title}",
            ]
            with open(args.github_env, "a", encoding="utf-8") as fh:
                fh.write("\n".join(env_lines) + "\n")

        if args.notes_banner_file:
            Path(args.notes_banner_file).write_text(resolution.notes_banner, encoding="utf-8")

        if args.as_json:
            print(json.dumps(asdict(resolution), ensure_ascii=True))

        return 0

    return 1


if __name__ == "__main__":
    raise SystemExit(main())
