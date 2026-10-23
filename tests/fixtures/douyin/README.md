# 抖音分享页 fixtures

三份脱敏后的 `_ROUTER_DATA` 片段，供 `src/providers/douyin.rs` 的离线单测使用：

| 文件 | 场景 |
| --- | --- |
| `normal.html` | 普通视频：能解析出标题、作者、时长与合流地址 |
| `image_post.html` | 图文：没有 `video` 字段，不能当视频下载 |
| `no_media.html` | 有 `video` 字段但没有 `play_addr` / `download_addr` |

其中的域名、ID、作者与标题都已脱敏：ID 用全 0 占位，昵称统一为「作者A」，媒体地址
用 `example.com`，只保留解析需要的结构。
