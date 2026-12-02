"""Compose the promotional images from the current release's window captures."""

import argparse
from pathlib import Path
import re
import subprocess
from zipfile import ZIP_DEFLATED, ZipFile

from PIL import Image, ImageDraw, ImageFont, ImageOps

from capture import SAMPLES


def font(style, size):
    path = subprocess.check_output(
        ["fc-match", "--format", "%{file}", f"Open Sans:style={style}"], text=True
    )
    return ImageFont.truetype(path, size)


def canvas(height):
    # Project each pixel onto a diagonal from violet to midnight blue.
    palette = ((41, 32, 74), (21, 28, 54), (8, 21, 38))
    diagonal = Image.linear_gradient("L").rotate(-34, resample=Image.Resampling.BICUBIC)
    diagonal = ImageOps.autocontrast(diagonal.crop((55, 55, 201, 201))).resize((1600, height))
    return ImageOps.colorize(diagonal, *palette[::2], mid=palette[1])


def title(image, heading, subtitle):
    draw = ImageDraw.Draw(image)
    draw.text((64, 46), heading, font=font("Bold", 51), fill="#fafbff")
    draw.text((66, 116), subtitle, font=font("Regular", 26), fill="#c6d6ee")


def window(image, captures, name, xy, box):
    with Image.open(captures / f"{name}.png") as source:
        shot = ImageOps.contain(source.convert("RGB"), box, Image.Resampling.LANCZOS)
    mask = Image.new("L", shot.size)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, shot.width - 1, shot.height - 1), radius=13, fill=255)
    image.paste(shot, xy, mask)
    ImageDraw.Draw(image).rounded_rectangle(
        (xy[0], xy[1], xy[0] + shot.width - 1, xy[1] + shot.height - 1),
        radius=13, outline="#4b5772", width=2,
    )


def main(tag, icon, captures, output):
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise SystemExit("Expected vMAJOR.MINOR.PATCH")
    output.mkdir(parents=True, exist_ok=True)

    hero = canvas(1000)
    with Image.open(icon) as source:
        logo = source.convert("RGBA").resize((96, 96), Image.Resampling.LANCZOS)
    hero.paste(logo, (60, 53), logo)
    draw = ImageDraw.Draw(hero)
    draw.text((169, 60), "AssetCraft", font=font("Bold", 60), fill="#fafbff")
    draw.text((170, 144), tag, font=font("Bold", 27), fill="#8fdbff")
    draw.multiline_text(
        (66, 235), "Your creative\nassets, in view.", font=font("Bold", 65), fill="#fafbff", spacing=4
    )
    draw.multiline_text(
        (69, 435), "A local library with dedicated previews\nfor models, media, fonts and more.",
        font=font("Regular", 26), fill="#c6d6ee", spacing=6,
    )
    window(hero, captures, "model", (678, 75), (850, 580))
    window(hero, captures, "library", (65, 560), (930, 390))
    hero.save(output / "assetcraft-promo.png", optimize=True)

    collection = canvas(1000)
    title(collection, "Browse your creative library", "Organize images, models, textures, fonts and media in one workspace.")
    window(collection, captures, "library", (65, 190), (1470, 765))
    collection.save(output / "assetcraft-library.png", optimize=True)

    model = canvas(880)
    title(model, "Explore models in 3D", "Orbit the model, change projection and inspect the wireframe.")
    window(model, captures, "model", (65, 195), (885, 610))
    ImageDraw.Draw(model).text((980, 290), "Wireframe", font=font("Bold", 34), fill="#fafbff")
    window(model, captures, "wireframe", (980, 355), (554, 410))
    model.save(output / "assetcraft-3d.png", optimize=True)

    media = canvas(900)
    title(media, "Preview media and fonts", "Play a clip, inspect a waveform or try a font with your own text.")
    window(media, captures, "video", (65, 195), (855, 650))
    window(media, captures, "font", (945, 176), (590, 322))
    window(media, captures, "audio", (945, 525), (590, 322))
    media.save(output / "assetcraft-media-and-fonts.png", optimize=True)

    repo = Path(__file__).resolve().parents[3]
    with ZipFile(output / "assetcraft-preview-gallery.zip", "w", ZIP_DEFLATED) as gallery:
        for name in ("library", *SAMPLES, "glyphs", "wireframe"):
            gallery.write(captures / f"{name}.png", f"previews/{name}.png")
        for name in ("LICENSE", "NOTICE", "ATTRIBUTION.md"):
            gallery.write(repo / name, name)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tag")
    for arg in ("icon", "captures", "output"):
        parser.add_argument(arg, type=Path)
    main(**vars(parser.parse_args()))
