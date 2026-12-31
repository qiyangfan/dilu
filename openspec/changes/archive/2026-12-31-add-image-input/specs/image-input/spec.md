# Spec Delta

## Purpose

让用户把剪贴板或本地图片作为消息附件交给支持图片输入的模型，并在输入、排队、会话分支和导出中保持附件完整且可验证。

## ADDED Requirements

### Requirement: Image attachments have explicit limits and formats
系统 SHALL 只接受 PNG、JPEG、WebP、GIF 图片，单条用户消息最多 10 张、单张解码后最多 5 MiB、合计最多 20 MiB。格式 SHALL 按实际字节识别，不信任文件扩展名；不符合限制或内容不是有效图片时 MUST 返回明确错误并保留已有草稿。

#### Scenario: Accept supported images within limits
- **WHEN** 用户提供 1 到 10 张内容有效、格式受支持且大小在限制内的图片
- **THEN** 这些图片作为附件被接受，顺序与提供顺序一致

#### Scenario: Reject unsupported or oversized images
- **WHEN** 用户提供非图片文件、不在允许列表的格式、空文件、单张超过 5 MiB 或合计超过 20 MiB 的图片
- **THEN** 系统拒绝该次添加并给出明确错误，输入框已有文字和附件保持不变

#### Scenario: Reject more than the per-message limit
- **WHEN** 添加图片后待发送附件数量会超过 10 张
- **THEN** 系统拒绝超出部分并保留此前已接受的附件

### Requirement: Image attachments are explicit message content
用户消息 SHALL 可以同时包含文字和图片附件，也 SHALL 允许只有图片没有文字。提交时文字和附件按输入框内容一并组成一条用户消息；纯文字消息行为保持不变。文字为空且没有附件的提交 MUST 被拒绝。

#### Scenario: Submit text with images
- **WHEN** 输入框包含文字和两张待发送图片且用户提交
- **THEN** 消息包含该文字和按顺序排列的两张图片，输入框文字与待发送附件被清空

#### Scenario: Submit an image-only message
- **WHEN** 输入框文字为空但至少有一张待发送图片且用户提交
- **THEN** 消息仅包含这些图片并被正常发送

#### Scenario: Reject an empty submission
- **WHEN** 输入框文字为空且没有待发送图片
- **THEN** 不产生消息也不发送请求

### Requirement: Images are sent only to image-capable models
当消息包含图片附件时，系统 SHALL 要求所选模型明确声明支持图片输入能力。能力未声明、未知或明确为不支持时 MUST 在发送前返回明确的不支持错误，不得把图片静默丢弃或只发送文字。纯文字请求 SHALL 不受该能力声明缺失影响。

#### Scenario: Send images to a capable model
- **WHEN** 所选模型明确声明支持图片输入且消息包含图片
- **THEN** 请求被允许发送并携带全部图片附件

#### Scenario: Reject images for an incapable or unknown model
- **WHEN** 所选模型明确不支持图片输入，或其能力未知（未登记模型、别名或自定义端点）
- **THEN** 请求在发出前被拒绝并返回明确的不支持能力错误，已有草稿保留

#### Scenario: Text-only request with unknown capability
- **WHEN** 所选模型能力未知但请求只包含文字
- **THEN** 请求按原有规则允许发送

### Requirement: Attachments survive queueing, editing, and branching
排队消息 SHALL 携带提交时的文字与图片附件；编辑最近一条用户消息 SHALL 用输入框当前文字与附件替换并生成新记录，不自动继承被替换消息的附件；撤回、回溯、分叉和重放 SHALL 保留活跃分支上消息的附件，原始记录及其字节不得被改写。

#### Scenario: Queue a message with images while busy
- **WHEN** 回合进行中用户提交带图片的消息
- **THEN** 排队项保存文字和图片，并在投递时作为同一条用户消息发送

#### Scenario: Edit replaces attachments explicitly
- **WHEN** 用户编辑最近一条带图片的用户消息并提交仅含新文字与另一张图片的输入
- **THEN** 新分支上的用户消息包含新文字和另一张图片，原消息记录及其图片仍可通过原路径读取

#### Scenario: Fork and rewind preserve attachments
- **WHEN** 会话在包含图片的消息处分叉或回溯后重新打开
- **THEN** 恢复的消息仍包含原图片附件，未选中的分支记录保持可读

#### Scenario: Compression does not delete stored attachments
- **WHEN** 上下文压缩或淘汰从模型视图中省略包含图片的旧消息
- **THEN** 会话记录中的图片附件保持不变且仍可随历史路径恢复

### Requirement: Export and side channels do not leak or drop attachments
导出 SHALL 只输出附件摘要，不得输出图片 base64 或原始文件名/路径；btw 旁路 SHALL 保持纯文本并拒绝带图片的提交且保留草稿。

#### Scenario: Export a conversation containing images
- **WHEN** 用户导出包含图片消息的活跃分支
- **THEN** 导出文本包含每张图片的格式和大小摘要，不包含 base64 数据和原文件名

#### Scenario: Reject btw with pending images
- **WHEN** 输入框有待发送图片时用户触发 btw 提问
- **THEN** btw 不发送并给出提示，文字和图片草稿保持不变

### Requirement: Image failures preserve user drafts
图片读取、校验、能力检查或协议拒绝失败时，系统 MUST NOT 自动发送消息，也 MUST NOT 清空输入框中的文字和待发送图片，用户可以在调整后重试或删除附件。

#### Scenario: Clipboard read fails
- **WHEN** 剪贴板中没有图片或读取命令不可用
- **THEN** 系统显示本地化错误并保留当前输入和已有附件

#### Scenario: Submit is rejected by capability check
- **WHEN** 用户提交带图片的草稿但当前模型未声明支持图片输入
- **THEN** 系统拒绝提交并显示提示，文字和全部待发送图片仍留在输入框
