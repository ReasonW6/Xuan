"""Draws the program icons: a sheet held by a clip, with an older one behind it."""
from pathlib import Path
from PIL import Image, ImageDraw

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
S = 1024


def draw(tile, older, sheet, small):
    image = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    pen = ImageDraw.Draw(image)
    edge = 0 if small else 32
    pen.rounded_rectangle((edge, edge, S - 1 - edge, S - 1 - edge), 210, fill=tile)
    # A gap in the color of the tile keeps the two sheets apart, and more so when small.
    gap = 64 if small else 44
    left, top, right, bottom = (160, 150, 680, 770) if small else (206, 192, 660, 736)
    shift = 170 if small else 160
    pen.rounded_rectangle((left + shift, top + shift, right + shift, bottom + shift - 40), 60, fill=older)
    pen.rounded_rectangle((left - gap, top - gap, right + gap, bottom + gap), 60 + gap, fill=tile)
    pen.rounded_rectangle((left, top, right, bottom), 60, fill=sheet)
    # The clip is cut out of the upper edge.
    middle = (left + right) / 2
    pen.rounded_rectangle((middle - 108, top - 80, middle + 108, top + 92), 52, fill=tile)
    return image


def save(name, *colors):
    frames = [draw(*colors, small=size <= 24).resize((size, size), Image.LANCZOS) for size in SIZES]
    frames[-1].save(Path(__file__).with_name(name), format="ICO", append_images=frames[:-1],
                    sizes=[(size, size) for size in SIZES])


if __name__ == "__main__":
    save("xuan.ico", (104, 152, 214, 255), (184, 211, 242, 255), (255, 255, 255, 255))
    save("xuan-paused.ico", (142, 149, 158, 255), (196, 201, 208, 255), (255, 255, 255, 255))
