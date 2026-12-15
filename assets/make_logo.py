import sys
from PIL import Image, ImageDraw
out = sys.argv[1]
S = 1024
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(img)
d.rounded_rectangle([0, 0, S - 1, S - 1], radius=190, fill=(0, 0, 0, 255))
W = (255, 255, 255, 255)
# "R" cuya panza es un botón de play
d.rectangle([292, 232, 392, 792], fill=W)                 # trazo vertical
d.polygon([(392, 232), (392, 572), (722, 402)], fill=W)   # panza = triángulo de play
d.polygon([(432, 600), (552, 600), (762, 792), (642, 792)], fill=W)  # pierna
img.save(f"{out}/ripfy-1024.png")
for s in (512, 256):
    img.resize((s, s), Image.LANCZOS).save(f"{out}/ripfy-{s}.png")
img.save(f"{out}/ripfy.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
