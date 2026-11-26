"""把 PodPop 的 AirPods Pro 旋轉圖（12 × 8 格的 sprite sheet，一圈 96 格）縮成藍牙卡片用的大小。

素材來源：karimdc5/Airpods-Popup-Windows-PC-（MIT）的 src/podpop/assets/turntable/pro_buds.png、pro_case.png，
是他們用程式（signed distance field + ray marching）自己算出來的，見 crates/bluetooth/assets/CREDITS.md。

只在開發時執行一次（需要 Pillow），程式本身只讀產出的 PNG：
    python scripts/make_airpods_sprite.py pro_buds.png crates/bluetooth/assets/pro_buds.png 104 90
    python scripts/make_airpods_sprite.py pro_case.png crates/bluetooth/assets/pro_case.png 104 80
格子大小要跟 crates/bluetooth 的 BUDS_W／BUDS_H、CASE_W／CASE_H 一致。
"""

import sys

from PIL import Image

COLS, ROWS = 12, 8


def main(src: str, dst: str, w: int, h: int) -> None:
    im = Image.open(src).convert("RGBA")
    fw, fh = im.width // COLS, im.height // ROWS
    out = Image.new("RGBA", (w * COLS, h * ROWS), (0, 0, 0, 0))
    for r in range(ROWS):
        for c in range(COLS):
            f = im.crop((c * fw, r * fh, (c + 1) * fw, (r + 1) * fh))
            # 等比例縮進 w × h，置中
            s = min(w / fw, h / fh)
            f = f.resize((round(fw * s), round(fh * s)), Image.LANCZOS)
            out.paste(f, (c * w + (w - f.width) // 2, r * h + (h - f.height) // 2))
    out.save(dst, optimize=True)
    print(f"{COLS * ROWS} frames, {w}x{h} each -> {dst}")


if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2], int(sys.argv[3]), int(sys.argv[4]))
