# 01 — 老容器族大文件流式 STORE 的校验和竞态

Type: task Status: open (2026-12-18)

RAR5 的 STORE 已改成单遍写（`write_store_file`：同长占位头回填，多卷明文
`-htb` 首块走临时快照），但 RAR4 与 RAR13 的大文件（≥
`STREAM_COMPRESS_THRESHOLD` = 64 MiB）流式路径仍有同类问题：它们**先算成员
CRC/滚动校验和，之后重新打开源路径做载荷**。期间同尺寸原地改写会让归档写出
「旧校验和 + 新内容（或新旧混合）」，创建本身不报错，直到以后校验/解压才失败。

缓冲路径（< 64 MiB 或 RAR4 的 deferred solid append）是一次 `read_to_end` 到
`Vec`，哈希、压缩、写出都用同一份内存数据，不受影响。

## 影响点

### RAR4（`crates/rar/src/format/rar4/write/stream.rs`）

- 显式 `-m0` 以及探测不可压后被降为 level 0 的大成员：`add_rar4_file_streaming`
  L63–88 打开源文件读一遍只算 CRC32，不开 spill；随后 L216 把
  `source_path` 指回原路径，L257/L263 第二次 `File::open` 读载荷。
- 压缩不划算（`compressed >= file_size` 且 ``!rar4_solid_never_stores``）的回退
  分支：L90–194 用 `CrcReader` 在压缩读取时算 CRC，写入 spill；判定回退
  STORE 后 L204–210 丢掉 spill，L216 再指回源路径重读，CRC 仍来自压缩那一遍。
- 压缩成功分支写的是 spill（第一遍读取的派生物），与 CRC 同源，安全。

### RAR13（`crates/rar/src/format/rar13/write.rs`）

- `add_rar13_file_streaming` 的 Pass 1（L360–377）单独打开源文件读完整员算
  16 位滚动校验和；Pass 2（L410–454）才再次处理源文件。
- `store_only`（`level == 0` 或非 solid 探测不可压）直接把 `payload_path`
  指回源路径（L411）；之后 L470 再 `File::open` 拷贝/加密成载荷。
- 压缩分支虽然写的是 spill，但编码器读的也是重新打开的原路径（L413），所以
  RAR13 的大成员**压缩和 STORE 都受影响**：只要 Pass 1 与 Pass 2 之间源文件
  被同尺寸改写，归档头的 `file_crc` 就与载荷不符。
- 顺带记录：`add_file_rar13`（L856–858）上方注释说大成员会流式为 STORE，与
  `add_rar13_file_streaming` 实际在 Pass 2 仍尝试压缩不符，修复时一并校正。

## 判读

- RAR5 的旧 STORE 出于内存有界而选择两遍读源；RAR4/RAR13 更早就把大成员压缩
  落进 spill，但 STORE/回退分支为了省临时文件又回到直接重读源路径，留下同一类
  TOCTOU。
- 这次 L 阶段修复里 RAR4/RAR13 的校验和字段和分卷布局都比 RAR5 简单：RAR4
  每个卷段头都带整员 CRC，RAR13 每个片段头带截至该片的滚动校验和，而且
  RAR13 已明确「无法盲流式发射分卷片段，必须先有 spill」。首选方案是**不再
  假设源路径可重读**，而不是像 RAR5 那样给每种头做回填。

## 待定 / 倾向方向

1. **RAR4 STORE（含 level 0 和压缩回退）**：把第一遍改成「复制源文件到临时
   spill 并同时算 CRC」，之后载荷从 spill 流式写（加密也读 spill）。spill 已
   有 `SpillGuard` / `create_temp` 基础设施；代价是 STORE 大成员多一份源大小
   的临时磁盘写。若不想为 level 0 付这份写，可另做 RAR4 头回填（注意头 CRC
   16 位校验和与 `-hp` 重加密），但优先级低于正确性。
2. **RAR13 Pass 1/Pass 2 合并**：`store_only` 走复制到 spill 同时算滚动校验和；
   压缩分支把源读取包成哈希 reader（或在 `encode_member_streaming` 消费源时
   累计滚动校验和），确保哈希、压缩输出（或 STORE spill）、写出都来自同一次
   源读取。之后去掉独立的 Pass 1 整员预读。
3. **超长文件与取消/进度**：RAR4 的复制+哈希、RAR13 的哈希封装都要保留现有
   每 1 MiB 取消检查与进度语义；spill 复制失败/取消按 `SpillGuard` 清理，不能
   在失败时留下临时文件。

## 验收

- 回归测试沿用 RAR5 的进度回调触发方式：构造 ≥ 64 MiB（可用确定性生成，避免
  大 fixture 入库）的源文件，在第一个正进度事件后原地改写剩余内容，覆盖
  RAR4 的 `-m0`/压缩回退/分卷/加密分支与 RAR13 的 STORE/压缩/分卷分支，归档
  `verify()` 必须通过（修复前应能复现失败）。
- 现有语料对拍（RAR4 创建、RAR13 创建、WinRAR 互操作）保持逐字节一致；正常
  无改写的源文件字节不变（只改变内部读取/快照路径，不改变头字段或压缩输出）。

## 相关

- 已修复的 RAR5 先例：`crates/rar/src/format/rar5/write/stream.rs`
  （`write_store_file` / `HashingFile`）、
  `rar5_roundtrip::store_member_checksums_follow_a_source_rewritten_mid_write`。
- 现有流式入口：RAR4 `add_rar4_file_streaming`、RAR13
  `add_rar13_file_streaming`；临时文件机制见 `crates/rar/src/fs/atomic.rs`
  （`create_temp`）与 `format/dispatch/io_adapters.rs::SpillGuard`。
