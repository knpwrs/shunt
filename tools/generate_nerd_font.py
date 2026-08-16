#!/usr/bin/env python3
"""Generate Shunt's static Nerd Font glyph indices from pinned inputs."""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import shutil
import subprocess
import tempfile
import urllib.request
from pathlib import Path

VERSION = "3.5.0"
SOURCE_URL = (
    "https://raw.githubusercontent.com/ryanoasis/nerd-fonts/"
    f"v{VERSION}/glyphnames.json"
)
SOURCE_SHA256 = "0842e1a0f6a2e3d8fa7fd22b5aab4ff93878269c8c2c9155b307f000eaea0f94"
REFERENCE_FONT_URL = (
    "https://raw.githubusercontent.com/ryanoasis/nerd-fonts/"
    f"v{VERSION}/patched-fonts/JetBrainsMono/NoLigatures/"
    "JetBrainsMonoNLNerdFontMono-Regular.ttf"
)
REFERENCE_FONT_SHA256 = "602e490988d13d224808d6febbef3d8fec3c8abfd2d5549007697d902aead662"
ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "src" / "nerd_font.rs"
SOLIDITY_SCORES = Path(__file__).with_name("nerd_font_solidity.json")
PREFIX_PRIORITY = (
    "dev",
    "custom",
    "fa",
    "fae",
    "md",
    "cod",
    "seti",
    "oct",
    "linux",
    "ple",
    "weather",
    "iec",
    "indent",
    "pom",
)
VARIANT_SUFFIXES = {
    "bold",
    "fill",
    "filled",
    "inverse",
    "o",
    "outline",
    "outlined",
    "regular",
    "solid",
    "thin",
    "variant",
}
RASTER_SIZE = 128
RASTER_POINT_SIZE = 96


def normalize(value: str) -> str:
    return "".join(character for character in value.lower() if character.isalnum())


def concept_key(suffix: str) -> str:
    parts = re.split(r"[_-]+", suffix.lower())
    while len(parts) > 1 and parts[-1] in VARIANT_SUFFIXES:
        parts.pop()
    return normalize("".join(parts))


def rust_glyph(character: str) -> str:
    if len(character) != 1:
        raise ValueError(f"expected one Unicode scalar, got {character!r}")
    return f'"\\u{{{ord(character):x}}}"'


def fetch(url: str, expected_sha256: str) -> bytes:
    with urllib.request.urlopen(url) as response:
        payload = response.read()
    digest = hashlib.sha256(payload).hexdigest()
    if digest != expected_sha256:
        raise ValueError(
            f"download checksum changed: expected {expected_sha256}, got {digest}"
        )
    return payload


def load_catalog() -> dict[str, dict[str, str]]:
    catalog = json.loads(fetch(SOURCE_URL, SOURCE_SHA256))
    metadata = catalog.pop("METADATA")
    if metadata["version"] != VERSION:
        raise ValueError(f"catalog version is {metadata['version']}, expected {VERSION}")
    return catalog


def candidate_groups(
    catalog: dict[str, dict[str, str]],
) -> dict[str, list[tuple[str, str]]]:
    groups: dict[str, list[tuple[str, str]]] = {}
    for glyph_name, data in catalog.items():
        _, separator, suffix = glyph_name.partition("-")
        if not separator:
            continue
        key = concept_key(suffix)
        if key:
            groups.setdefault(key, []).append((glyph_name, data["char"]))
    return groups


def solidity_candidates(catalog: dict[str, dict[str, str]]) -> set[str]:
    return {
        glyph_name
        for variants in candidate_groups(catalog).values()
        if len(variants) > 1
        for glyph_name, _ in variants
    }


def load_solidity_scores(catalog: dict[str, dict[str, str]]) -> dict[str, float]:
    payload = json.loads(SOLIDITY_SCORES.read_text())
    expected_metadata = {
        "catalog_sha256": SOURCE_SHA256,
        "reference_font_sha256": REFERENCE_FONT_SHA256,
        "reference_font_url": REFERENCE_FONT_URL,
        "version": VERSION,
    }
    if payload.get("metadata") != expected_metadata:
        raise ValueError("solidity score metadata does not match the pinned inputs")

    scores = payload.get("scores")
    if not isinstance(scores, dict):
        raise ValueError("solidity scores must be an object")
    expected_names = solidity_candidates(catalog)
    if set(scores) != expected_names:
        missing = sorted(expected_names - set(scores))
        extra = sorted(set(scores) - expected_names)
        raise ValueError(f"solidity score names differ: missing={missing}, extra={extra}")
    if not all(isinstance(score, (int, float)) and score >= 0 for score in scores.values()):
        raise ValueError("solidity scores must be non-negative numbers")
    return scores


def measure_character(magick: str, font: Path, character: str) -> float:
    result = subprocess.run(
        [
            magick,
            "-size",
            f"{RASTER_SIZE}x{RASTER_SIZE}",
            "-background",
            "none",
            "-fill",
            "white",
            "-font",
            str(font),
            "-pointsize",
            str(RASTER_POINT_SIZE),
            "-gravity",
            "center",
            f"label:{character}",
            "-format",
            "%[fx:mean.a]",
            "info:",
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    return round(float(result.stdout), 8)


def measure_solidity_scores(catalog: dict[str, dict[str, str]]) -> dict[str, float]:
    magick = shutil.which("magick")
    if magick is None:
        raise RuntimeError("ImageMagick's `magick` executable is required to measure glyphs")

    font_bytes = fetch(REFERENCE_FONT_URL, REFERENCE_FONT_SHA256)
    candidates = sorted(solidity_candidates(catalog))
    with tempfile.NamedTemporaryFile(suffix=".ttf") as font:
        font.write(font_bytes)
        font.flush()
        font_path = Path(font.name)

        def measure(glyph_name: str) -> tuple[str, float]:
            return (
                glyph_name,
                measure_character(magick, font_path, catalog[glyph_name]["char"]),
            )

        worker_count = min(32, max(1, (os.cpu_count() or 1) * 2))
        with concurrent.futures.ThreadPoolExecutor(max_workers=worker_count) as executor:
            scores = dict(executor.map(measure, candidates))

    payload = {
        "metadata": {
            "catalog_sha256": SOURCE_SHA256,
            "reference_font_sha256": REFERENCE_FONT_SHA256,
            "reference_font_url": REFERENCE_FONT_URL,
            "version": VERSION,
        },
        "scores": scores,
    }
    SOLIDITY_SCORES.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    return scores


def application_index(
    catalog: dict[str, dict[str, str]], scores: dict[str, float]
) -> dict[str, str]:
    priorities = {prefix: index for index, prefix in enumerate(PREFIX_PRIORITY)}
    applications: dict[str, str] = {}
    for concept, variants in candidate_groups(catalog).items():
        if len(variants) == 1:
            winner = variants[0][0]
        else:
            winner = min(
                variants,
                key=lambda item: (
                    -scores[item[0]],
                    priorities.get(item[0].partition("-")[0], len(priorities)),
                    item[0],
                ),
            )[0]
        applications[concept] = winner
        for glyph_name, _ in variants:
            suffix = glyph_name.partition("-")[2]
            applications[normalize(suffix)] = winner
    return applications


def render(catalog: dict[str, dict[str, str]], scores: dict[str, float]) -> str:
    applications = application_index(catalog, scores)
    lines = [
        f"// @generated by tools/generate_nerd_font.py from Nerd Fonts {VERSION}.",
        f"// Source: {SOURCE_URL}",
        f"// SHA-256: {SOURCE_SHA256}",
        "// Application variants select the greatest measured ink coverage.",
        f"// Reference font: {REFERENCE_FONT_URL}",
        f"// Reference font SHA-256: {REFERENCE_FONT_SHA256}",
        "",
        "#[cfg(test)]",
        "static GLYPHS: &[(&str, &str)] = &[",
    ]
    for name, data in sorted(catalog.items()):
        lines.append(f'    ("{name}", {rust_glyph(data["char"])}),')
    lines.extend((
        "];",
        "",
        "static APPLICATION_GLYPHS: &[(&str, &str)] = &[",
    ))
    for application, glyph_name in sorted(applications.items()):
        lines.append(
            f'    ("{application}", {rust_glyph(catalog[glyph_name]["char"])}),'
        )
    lines.extend((
        "];",
        "",
        "#[cfg(test)]",
        "pub(crate) fn by_name(name: &str) -> Option<&'static str> {",
        "    GLYPHS",
        "        .binary_search_by_key(&name, |(glyph_name, _)| glyph_name)",
        "        .ok()",
        "        .map(|index| GLYPHS[index].1)",
        "}",
        "",
        "pub(crate) fn by_application_key(key: &str) -> Option<&'static str> {",
        "    APPLICATION_GLYPHS",
        "        .binary_search_by_key(&key, |(application, _)| application)",
        "        .ok()",
        "        .map(|index| APPLICATION_GLYPHS[index].1)",
        "}",
        "",
        "#[cfg(test)]",
        "pub(crate) const fn glyph_count() -> usize {",
        "    GLYPHS.len()",
        "}",
        "",
        "#[cfg(test)]",
        "pub(crate) fn glyph_names_are_strictly_sorted() -> bool {",
        "    GLYPHS.windows(2).all(|pair| pair[0].0 < pair[1].0)",
        "}",
        "",
    ))
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--measure-solidity",
        action="store_true",
        help="remeasure application variants with the pinned reference font",
    )
    args = parser.parse_args()

    catalog = load_catalog()
    scores = (
        measure_solidity_scores(catalog)
        if args.measure_solidity
        else load_solidity_scores(catalog)
    )
    OUTPUT.write_text(render(catalog, scores))


if __name__ == "__main__":
    main()
