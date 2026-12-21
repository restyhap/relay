# Relay · 品牌资产

> 方案 A「三进一」曲线汇聚版（D-003）。所有 PNG 均由 SVG 渲染，可无损重出。

## 文件

| 文件 | 用途 |
|---|---|
| `preview.html` | **先看这个**：概念对比、尺寸阶梯、浅/深背景、托盘模拟、色板 |
| `concept-a.svg` | 最终方案母版（纵向，全出血 1024，macOS 用） |
| `concept-a-app.svg` | Windows / Linux 圆角版（纵向，透明内边距） |
| `concept-a-h.svg` | 横向旧版（旋转前），仅留档 |
| `concept-a1.svg` | 更早的「垂直总线」版，仅留档 |
| `concept-b.svg` / `concept-c.svg` | 备选方案，仅留档 |
| `tray-template.svg` | macOS 托盘模板（纯黑 + alpha，16 网格） |
| `concept-*-{1024,256,128,64,32,16}.png` | 尺寸阶梯 |
| `concept-*-16-zoom.png` | 16px 最近邻放大，用于可读性检查 |
| `concept-a-app-{512,256,128,64,32}.png` | 圆角应用图标 |

## 重新渲染

```bash
# 应用图标
rsvg-convert -w 1024 -h 1024 concept-a.svg -o concept-a-1024.png
rsvg-convert -w 16   -h 16   concept-a.svg -o concept-a-16.png

# 托盘
rsvg-convert -w 16 -h 16 tray-template.svg -o tray-template-16.png
rsvg-convert -w 32 -h 32 tray-template.svg -o tray-template-32.png

# Tauri 全套（选定后）
# tauri icon concept-a-1024.png
```

## 规范

- 主色 `#4F46E5`，墨色 `#0F172A`，深底 `#0B0F19`，浅底 `#EEF2FF`。
- 图标内不放文字、不用渐变、不用阴影。
- macOS 用全出血方形，不预切圆角；Windows/Linux 用 `concept-a-app.svg`。
- 托盘模板图必须纯黑 + alpha，不能带颜色。
- 16px 使用简化轮廓；如需更锐利，可为 16/32 单独出「三横 + 箭头」简化版。

## 待办

- [ ] 视觉验收：真实菜单栏 / 任务栏截图对比
- [ ] 生成 `.icns` / `.ico` / Linux hicolor 全套
- [ ] DMG 背景与 NSIS header/sidebar
- [ ] OG 图 1280×640、头像 512×512
