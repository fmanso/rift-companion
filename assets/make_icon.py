#!/usr/bin/env python3
"""Genera el icono de Rift Companion: icon.svg, icon.png e icon.ico.

Diseño propio, sin assets de terceros: fondo azul marino redondeado a juego
con la app y un cristal de grieta dorado con núcleo teal en el centro.
Formas simples para que se lea a 16 px.

Uso: python3 assets/make_icon.py   (requiere Pillow)
"""

from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
S = 4  # supersampling: se dibuja a 2048 y se reduce a 512


def p(x, y):
    return (x * S, y * S)


def draw_icon(size=512):
    img = Image.new("RGBA", (512 * S, 512 * S), (0, 0, 0, 0))

    # Fondo: degradado vertical azul marino con esquinas redondeadas.
    top = (19, 41, 75)      # #13294b
    bottom = (8, 18, 36)    # #081224
    grad = Image.new("RGBA", (1, 512 * S))
    for y in range(512 * S):
        t = y / (512 * S - 1)
        grad.putpixel((0, y), tuple(round(top[i] + (bottom[i] - top[i]) * t)
                                     for i in range(3)) + (255,))
    grad = grad.resize((512 * S, 512 * S))
    mask = Image.new("L", (512 * S, 512 * S), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [0, 0, 512 * S - 1, 512 * S - 1], radius=104 * S, fill=255)
    img.paste(grad, (0, 0), mask)

    # Halo teal suave tras el cristal.
    glow = Image.new("RGBA", img.size, (0, 0, 0, 0))
    ImageDraw.Draw(glow).ellipse(
        [p(116, 116), p(396, 396)], fill=(45, 212, 191, 90))
    glow = glow.filter(ImageFilter.GaussianBlur(48 * S))
    img.alpha_composite(Image.composite(
        glow, Image.new("RGBA", img.size, (0, 0, 0, 0)), mask))

    d = ImageDraw.Draw(img)
    # Fragmentos laterales pequeños.
    d.polygon([p(112, 300), p(140, 344), p(112, 388), p(84, 344)],
              fill=(45, 212, 191, 255))                    # teal
    d.polygon([p(400, 124), p(428, 168), p(400, 212), p(372, 168)],
              fill=(200, 170, 110, 255))                   # dorado app

    # Cristal central: rombo alargado con dos facetas doradas.
    apex, right, base, left, centre = (256, 72), (368, 256), (256, 440), \
        (144, 256), (256, 256)
    d.polygon([p(*apex), p(*centre), p(*base), p(*left)],
              fill=(176, 141, 62, 255))                    # faceta sombra
    d.polygon([p(*apex), p(*right), p(*base), p(*centre)],
              fill=(232, 199, 102, 255))                   # faceta luz

    # Núcleo teal: rombo interior.
    d.polygon([p(256, 164), p(308, 256), p(256, 348), p(204, 256)],
              fill=(45, 212, 191, 255))
    # Grieta: corte oscuro en zigzag sobre el núcleo.
    d.line([p(256, 164), p(238, 226), p(272, 282), p(256, 348)],
           fill=(8, 18, 36, 255), width=13 * S, joint="curve")

    # Borde dorado fino del fondo.
    d.rounded_rectangle([5 * S, 5 * S, 512 * S - 5 * S, 512 * S - 5 * S],
                        radius=100 * S, outline=(200, 170, 110, 160),
                        width=6 * S)
    return img.resize((size, size), Image.LANCZOS)


SVG = """<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">
  <!-- Icono de Rift Companion. Generado por assets/make_icon.py; no editar a mano. -->
  <defs>
    <linearGradient id="fondo" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#13294b"/>
      <stop offset="1" stop-color="#081224"/>
    </linearGradient>
    <radialGradient id="halo" cx="0.5" cy="0.5" r="0.5">
      <stop offset="0" stop-color="#2dd4bf" stop-opacity="0.35"/>
      <stop offset="1" stop-color="#2dd4bf" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <rect width="512" height="512" rx="104" fill="url(#fondo)"/>
  <circle cx="256" cy="256" r="150" fill="url(#halo)"/>
  <polygon points="112,300 140,344 112,388 84,344" fill="#2dd4bf"/>
  <polygon points="400,124 428,168 400,212 372,168" fill="#c8aa6e"/>
  <polygon points="256,72 256,256 256,440 144,256" fill="#b08d3e"/>
  <polygon points="256,72 368,256 256,440 256,256" fill="#e8c766"/>
  <polygon points="256,164 308,256 256,348 204,256" fill="#2dd4bf"/>
  <polyline points="256,164 238,226 272,282 256,348" fill="none"
            stroke="#081224" stroke-width="13" stroke-linejoin="round"/>
  <rect x="5" y="5" width="502" height="502" rx="100" fill="none"
        stroke="#c8aa6e" stroke-opacity="0.63" stroke-width="6"/>
</svg>
"""


def main():
    icon = draw_icon(512)
    icon.save(HERE / "icon.png")
    sizes = [(16, 16), (24, 24), (32, 32), (48, 48), (64, 64),
             (128, 128), (256, 256)]
    icon.save(HERE / "icon.ico", format="ICO", sizes=sizes)
    (HERE / "icon.svg").write_text(SVG, encoding="utf-8")
    for name in ("icon.svg", "icon.png", "icon.ico"):
        print(name, (HERE / name).stat().st_size, "bytes")


if __name__ == "__main__":
    main()
