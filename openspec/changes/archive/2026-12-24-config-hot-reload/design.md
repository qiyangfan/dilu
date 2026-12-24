# 设计：配置热加载（config-hot-reload）

## D1 检查点选在 `cache()`（读路径）而非独立 watcher

`CachingInterceptor::cache()` 是共享代每次取快照的唯一入口（decide 命中判定必经）。
在这里做「盘上 mtime 是否比装载时新」的一次 `symlink_metadata` 比较，代价是每次 decide
一次 stat——审批询问本身是低频事件（问一次记一次，后续全命中），开销可忽略。

不用 notify / inotify watcher：热加载的触发频率是「用户偶尔手工编辑文件」，轮询检查
（lazy check on access）完全够用，且不引入新依赖（deny.toml 不扩白名单）、无后台线程、
无平台差异问题。被否决备选：文件系统 watch——收益仅「0 延迟感知」，代价是新依赖 +
后台线程 + 平台特定代码，对单文件低频编辑场景不成比例。

## D2 mtime 语义与 fail closed

- 装载时记 `loaded_mtime: Option<SystemTime>`（`symlink_metadata().modified()`）。
- `refresh_from_disk()`：读当前 mtime——
  - 读到且 **==** 装载 mtime → 盘上没变，继续用内存；
  - 读到且 **≠**（更新或更旧，外部替换文件场景）→ `load()` 整份重读替换 entries 与
    corrupted，审计发 `approval_cache` 来源 `reloaded` 标记；
  - **读不到**（文件被删）→ 视同盘上缓存已不存在：清空内存条目、corrupted 置位
    （fail closed：想不清空缓存的用户不该删文件，删了就全部重新询问）。
- mtime 相等判定：macOS/APFS 与 ext4 的 mtime 精度足以区分「装载后有没有写」；
  同秒内先装载后被外部改写的极端窗口接受（文件编辑是人工低频操作，不做内容哈希——
  被否决备选：每次 decide 读全文比对哈希，开销与「每次 load」相同，等于没有缓存）。

## D3 写路径同步记账

`note_approval` 落盘后必须刷新 `loaded_mtime` 为写后 mtime——否则本次写盘会让下次
decide 误判「外部变更」触发整份重读，把刚记的内存条目替换成盘上旧快照（丢刚批准的
记录，用户被重复询问）。顺序：push 内存 → `persist_cache` 落盘 → 读 mtime 刷新。
落盘失败时保持原 mtime（下次 decide 会做一次无害重读，方向安全）。

## D4 与共享代（宿主 Arc）的关系

宿主持 `Arc<ApprovalCacheState>`（runtime.rs:372），`cache()` 快照内存代；mtime 检查
放在 `ApprovalCacheState` 自身（`refresh_from_disk`），宿主 Arc 与无共享代路径
（`CachingInterceptor::new` 每次直接 load）语义自然一致——前者增量刷新，后者本来就
每次读盘。插件停用 `invalidate_all` 只清内存不清盘上文件，与热加载正交：
invalidate 后下次 decide 若盘上 mtime 未变则继续用空内存（保持插件停用语义），
mtime 变了则整份重读盘上内容——顺序是「先 refresh 后判空」，插件停用后盘上既有条目
会回来。这是刻意的：停用插件清的是「进程内批准」，盘上持久批准是跨会话用户决策，
不应被停插件动作抹掉（与既有 spec「clears the in-process approval cache」措辞一致）。

## D5 翻转条件

- 若未来出现多个 L1 文件需要热加载（如技能索引、MCP 配置），mtime 检查模式提炼为
  配置系统通用「lazy reload 检查器」（带单测的公共 helper），本 change 的单文件实现
  不预建该抽象。
- 若出现毫秒级生效诉求（多进程协同编辑 approvals.json），改 watcher 方案并新立 ADR。
