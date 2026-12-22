"""Draws the program icons: two stacked cards, the front one with lines of text."""
from pathlib import Path
from PIL import Image, ImageDraw

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
S = 1024


def gradient(top, bottom):
    column = Image.new("RGBA", (1, S))
    for y in range(S):
        t = y / (S - 1)
        column.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
    return column.resize((S, S))


def rounded(box, radius):
    mask = Image.new("L", (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle(box, radius, fill=255)
    return mask


def draw(back, front, line, small):
    image = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    image.paste(gradient(*back), (0, 0), rounded((250, 60, 950, 780), 170))
    # A gap keeps the cards apart on any background.
    gap = rounded((14, 194, 806, 1010), 210)
    image.paste((0, 0, 0, 0), (0, 0), gap)
    image.paste(gradient(*front), (0, 0), rounded((74, 254, 746, 950), 160))
    pen = ImageDraw.Draw(image)
    rows = [(470, 580), (660, 440)] if small else [(420, 590), (580, 590), (740, 420)]
    thick = 100 if small else 72
    for y, right in rows:
        pen.rounded_rectangle((222, y, right, y + thick), thick / 2, fill=line)
    return image


def save(name, *colors):
    frames = [draw(*colors, small=size <= 24).resize((size, size), Image.LANCZOS) for size in SIZES]
    frames[-1].save(Path(__file__).with_name(name), format="ICO", append_images=frames[:-1],
                    sizes=[(size, size) for size in SIZES])


save("xuan.ico", ((151, 137, 255), (108, 99, 235)), ((92, 200, 255), (43, 122, 240)), (255, 255, 255, 255))
save("xuan-paused.ico", ((150, 150, 158), (120, 120, 128)), ((178, 178, 186), (134, 134, 142)), (255, 255, 255, 255))
