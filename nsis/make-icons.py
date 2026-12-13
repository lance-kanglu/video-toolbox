"""从程序图标合成 NSIS 安装包与卸载程序要用的图标。

两枚图标都以程序的 icon.ico 为底，右下角叠一个徽标：

- installer.ico: 绿色徽标 + 白色向下箭头与托盘 (表示安装)
- uninstaller.ico: 红色徽标 + 白色叉 (表示卸载)

徽标是只有左上角圆角的矩形，白色描边只画在上边、左上圆角与左边；右边与下边
贴着图标边缘，由程序图标自身的 alpha 轮廓裁切，不会凸出到透明区域。输出尺寸
16 / 24 / 32 / 48 / 64 / 128 / 256，帧格式为 BMP (NSIS 对 PNG 压缩帧支持不稳)。

用法 (在项目根目录)：

    python nsis\\make-icons.py
    python nsis\\make-icons.py --source .\\icon.ico --badge-side 0.50

依赖 Pillow。产物提交进仓库，日常构建不重新生成。
"""

import argparse
import math
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

SCRIPT_DIR = Path(__file__).resolve().parent
PROJECT_ROOT = SCRIPT_DIR.parent

ICON_SIZE = 256
SUPERSAMPLE = 4

# 徽标几何，全部是相对图标边长的比例：边长 0.50 的方块贴住右下角。
# 白描边压在浅色主体上会隐形；要求整条描边可见时缩到 0.25 左右。
BADGE_SIDE = 0.50
BADGE_RADIUS = 0.38
BADGE_STROKE = 0.024
# 图标自身有圆角，徽标贴边放置会被图标轮廓裁掉右下角，所以不再额外内缩
BADGE_INSET = 0.0

GREEN = (46, 160, 67, 255)
RED = (198, 40, 40, 255)
WHITE = (255, 255, 255, 255)

SIZES = [16, 24, 32, 48, 64, 128, 256]


def load_base(source: Path) -> Image.Image:
    """读取 icon.ico 的 256x256 帧，统一成 RGBA。"""
    if not source.is_file():
        raise SystemExit(f"找不到源图标：{source}")
    image = Image.open(source)
    image.size = (ICON_SIZE, ICON_SIZE)
    return image.convert("RGBA")


def draw_badge(
    canvas: Image.Image,
    color: tuple[int, int, int, int],
    kind: str,
    side_ratio: float,
    radius_ratio: float,
) -> None:
    """在画布右下角画徽标与中间的白字。"""
    size = canvas.size[0]
    draw = ImageDraw.Draw(canvas)

    right = size * (1 - BADGE_INSET)
    bottom = size * (1 - BADGE_INSET)
    side = side_ratio * size
    left = right - side
    top = bottom - side
    radius = radius_ratio * side
    line_width = max(2, round(BADGE_STROKE * size))

    # 圆角与直边必须共用同一组采样点。不能混用 draw.arc 与 draw.line:
    # arc 的线宽只向圆内侧扩展, line 的线宽居中在路径两侧, 两者接起来
    # 会错开半个线宽, 圆角与上/左边出现台阶。
    steps = 64
    center_x = left + radius
    center_y = top + radius

    def sample_arc(
        arc_radius: float, start_deg: float, end_deg: float
    ) -> list[tuple[float, float]]:
        points = []
        for i in range(steps + 1):
            angle = math.radians(start_deg + (end_deg - start_deg) * i / steps)
            points.append(
                (
                    center_x + arc_radius * math.cos(angle),
                    center_y + arc_radius * math.sin(angle),
                )
            )
        return points

    # 填充：只有左上角是圆角，其余三个角保持直角 (右下角稍后由图标轮廓裁切)
    arc_points = sample_arc(radius, 180, 270)
    outline = [(left + radius, top), (right, top), (right, bottom), (left, bottom)]
    outline.extend(arc_points)
    draw.polygon(outline, fill=color)

    # 描边只画上边、左上圆角与左边；右边和下边不画。
    # 用内外两条弧围成闭合多边形填充, 避免线端/拐角处理带来的锯齿。
    half = line_width / 2
    outer_arc = sample_arc(radius + half, 180, 270)
    inner_arc = sample_arc(radius - half, 270, 180)
    stroke_polygon = [
        outer_arc[-1],
        (right, top - half),
        (right, top + half),
        inner_arc[0],
        *inner_arc[1:],
        (left + half, bottom),
        (left - half, bottom),
        (left - half, top + radius),
        *outer_arc[1:],
    ]
    draw.polygon(stroke_polygon, fill=WHITE)

    center_x = (left + right) / 2
    center_y = (top + bottom) / 2
    if kind == "install":
        draw_install_glyph(draw, center_x, center_y, side)
    else:
        draw_uninstall_glyph(draw, center_x, center_y, side)


def draw_install_glyph(
    draw: ImageDraw.ImageDraw, center_x: float, center_y: float, side: float
) -> None:
    """白色向下箭头 + 托盘横线。"""
    width = max(3, round(0.055 * side))
    head = 0.13 * side
    shaft_bottom = center_y + 0.04 * side
    draw.line(
        [(center_x, center_y - 0.20 * side), (center_x, shaft_bottom)],
        fill=WHITE,
        width=width,
    )
    draw.polygon(
        [
            (center_x - head, shaft_bottom - 0.01 * side),
            (center_x + head, shaft_bottom - 0.01 * side),
            (center_x, shaft_bottom + head),
        ],
        fill=WHITE,
    )
    tray_y = center_y + 0.17 * side
    draw.line(
        [(center_x - 0.22 * side, tray_y), (center_x + 0.22 * side, tray_y)],
        fill=WHITE,
        width=width,
    )


def draw_uninstall_glyph(
    draw: ImageDraw.ImageDraw, center_x: float, center_y: float, side: float
) -> None:
    """白色叉，线端补圆点当作圆头。"""
    width = max(3, round(0.060 * side))
    arm = 0.13 * side
    for dx, dy in ((-1, -1), (-1, 1)):
        start = (center_x + dx * arm, center_y + dy * arm)
        end = (center_x - dx * arm, center_y - dy * arm)
        draw.line([start, end], fill=WHITE, width=width)
        for point in (start, end):
            draw.ellipse(
                [
                    point[0] - width / 2,
                    point[1] - width / 2,
                    point[0] + width / 2,
                    point[1] + width / 2,
                ],
                fill=WHITE,
            )


def compose(
    kind: str, base: Image.Image, side_ratio: float, radius_ratio: float
) -> Image.Image:
    """底图 + 徽标，并用底图自身的 alpha 裁掉图标圆角之外的部分。"""
    canvas = base.resize(
        (ICON_SIZE * SUPERSAMPLE, ICON_SIZE * SUPERSAMPLE), Image.LANCZOS
    )
    draw_badge(canvas, GREEN if kind == "install" else RED, kind, side_ratio, radius_ratio)

    mask = base.resize(canvas.size, Image.LANCZOS).getchannel("A")
    canvas.putalpha(ImageChops.multiply(canvas.getchannel("A"), mask))
    return canvas


def write_ico(
    kind: str,
    path: Path,
    base: Image.Image,
    side_ratio: float,
    radius_ratio: float,
) -> None:
    image = compose(kind, base, side_ratio, radius_ratio)
    image.save(
        path,
        format="ICO",
        sizes=[(size, size) for size in SIZES],
        bitmap_format="bmp",
    )
    print(f"已生成 {path} ({path.stat().st_size} 字节，共 {len(SIZES)} 个尺寸)")


def main() -> None:
    parser = argparse.ArgumentParser(description="从 icon.ico 合成安装/卸载图标")
    parser.add_argument(
        "--source",
        default=str(PROJECT_ROOT / "icon.ico"),
        help="程序图标路径 (默认项目根目录的 icon.ico)",
    )
    parser.add_argument(
        "--out-dir",
        default=str(SCRIPT_DIR / "icons"),
        help="输出目录 (默认 nsis\\icons)",
    )
    parser.add_argument(
        "--badge-side",
        type=float,
        default=BADGE_SIDE,
        help=f"徽标边长占图标边长的比例 (默认 {BADGE_SIDE})",
    )
    parser.add_argument(
        "--badge-radius",
        type=float,
        default=BADGE_RADIUS,
        help=f"徽标左上圆角占徽标边长的比例 (默认 {BADGE_RADIUS})",
    )
    args = parser.parse_args()

    source = Path(args.source).resolve()
    out_dir = Path(args.out_dir).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    base = load_base(source)

    write_ico("install", out_dir / "installer.ico", base, args.badge_side, args.badge_radius)
    write_ico("uninstall", out_dir / "uninstaller.ico", base, args.badge_side, args.badge_radius)


if __name__ == "__main__":
    main()
