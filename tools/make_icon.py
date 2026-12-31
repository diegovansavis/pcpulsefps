"""Gera Assets/app.ico em varios tamanhos a partir de Assets/app.png.

O icone multi-tamanho fica nitido na bandeja (16/20/24), atalho e Menu
Iniciar (32/48) e instalador (128/256), sem depender de arquivo solto.
"""
from PIL import Image

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]

def main() -> None:
    image = Image.open("Assets/app.png").convert("RGBA")
    image.save("Assets/app.ico", format="ICO", sizes=[(s, s) for s in SIZES])

if __name__ == "__main__":
    main()
