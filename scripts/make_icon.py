#!/usr/bin/env python3
"""绘制 Hippo 应用图标 → assets/hippo-1024.png 与 assets/Hippo.icns。

纯代码绘制（PIL，4 倍超采样抗锯齿），颜色与界面强调色一致（冷青 + 深石板）。
需要 macOS 自带的 iconutil。生成物已提交，打包时不再依赖 PIL。
用法：python3 scripts/make_icon.py
"""
import os
import shutil
import subprocess
import tempfile
from PIL import Image, ImageDraw

S = 4            # 超采样倍数
N = 1024         # 输出边长
BG = (23, 27, 34)          # 深石板
TEAL = (53, 191, 201)      # 主色：与界面强调色 hsl(184,58%,50%) 一致
MUZZLE = (143, 227, 232)   # 吻部：同色系提亮，和脸区分
EAR_IN = (31, 142, 153)    # 耳内：同色系压暗


def draw() -> Image.Image:
    im = Image.new("RGBA", (N * S, N * S), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)

    def rr(box, r, fill):
        d.rounded_rectangle([v * S for v in box], radius=r * S, fill=fill)

    def circ(cx, cy, r, fill):
        d.ellipse([(cx - r) * S, (cy - r) * S, (cx + r) * S, (cy + r) * S], fill=fill)

    def ell(cx, cy, rx, ry, fill):
        d.ellipse([(cx - rx) * S, (cy - ry) * S, (cx + rx) * S, (cy + ry) * S], fill=fill)

    rr((100, 100, 924, 924), 190, BG)                 # macOS 图标底板（四周留 100 边距）
    for cx in (372, 652):                              # 耳朵
        circ(cx, 318, 66, TEAL)
        circ(cx, 322, 34, EAR_IN)
    rr((292, 300, 732, 650), 170, TEAL)                # 头
    rr((232, 500, 792, 790), 145, MUZZLE)              # 吻部（河马的标志）
    for cx in (404, 620):                              # 鼻孔
        ell(cx, 628, 31, 44, BG)
    for cx in (418, 606):                              # 眼睛
        circ(cx, 418, 30, BG)
        circ(cx - 8, 408, 9, TEAL)                     # 高光
    return im.resize((N, N), Image.LANCZOS)


def main():
    root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
    out = os.path.join(root, "assets")
    os.makedirs(out, exist_ok=True)
    img = draw()
    img.save(os.path.join(out, "hippo-1024.png"))
    iconset = os.path.join(tempfile.mkdtemp(), "Hippo.iconset")
    os.makedirs(iconset)
    for size in (16, 32, 64, 128, 256, 512, 1024):
        r = img.resize((size, size), Image.LANCZOS)
        if size <= 512:
            r.save(os.path.join(iconset, f"icon_{size}x{size}.png"))
        if size >= 32:
            r.save(os.path.join(iconset, f"icon_{size // 2}x{size // 2}@2x.png"))
    subprocess.run(["iconutil", "-c", "icns", iconset, "-o", os.path.join(out, "Hippo.icns")], check=True)
    shutil.rmtree(os.path.dirname(iconset))
    print("已生成 assets/hippo-1024.png 与 assets/Hippo.icns")


if __name__ == "__main__":
    main()
