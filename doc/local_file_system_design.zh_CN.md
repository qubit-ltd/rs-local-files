# Qubit Local Files 本地文件系统完整设计

[English design document](local_file_system_design.md) ·
[用户手册](user_guide.zh_CN.md) · [README](../README.zh_CN.md)

> 状态：规范性设计文档，适用当前 qubit-local-files 0.6
>
> 最后更新：2026-11-18

本文适用于当前 0.6 版本，定义同步本地文件系统核心和可选 `async` facade。该 facade
通过有界 worker 执行阻塞文件操作，不承诺内核原生异步文件 I/O。英文版
[完整设计](local_file_system_design.md)应与本文保持语义一致。

本文定义 `qubit-local-files` 的完整、稳定设计。公共 API、平台实现、测试、README 和用户
指南都应与本文保持一致。本文描述库完成后的最终形态。

文中的“必须”“不得”“应当”用于表达规范性要求；代码片段用于说明 API 形态，具体
`const`、`inline` 等非语义修饰不属于设计契约。

## 0. 术语

| 术语 | 本文含义 |
| --- | --- |
| Host | 调用进程通过操作系统可见的本地 namespace；Unix 通常以 `/` 为根，Windows 可以包含多个 volume/prefix root |
| Rooted | 由一个已打开目录 descriptor/handle 锚定、对调用方呈现独立虚拟根 `/` 的本地 namespace |
| namespace path | 调用方传给某个 `LocalFileSystem`、或由它返回的路径；只在该对象的坐标系内解释 |
| Host diagnostic path | Rooted 对象对应的 Host 侧 best-effort 路径提示；只用于诊断，不授予访问能力 |
| PWD | 当前适用的工作目录：Host 使用进程全局 PWD，Rooted 使用实例持有的 namespace-absolute 虚拟 PWD |
| authority | 实际授予 namespace 访问能力的操作系统对象；Rooted 中是构造时打开的根 handle |
| native path/name | 使用 `Path`/`OsStr` 表达、保留平台原生 byte 或 code unit 的路径或名称 |
| canonical component | 为跨抽象层传输而定义、可逆编码成 UTF-8 的单个 native 名称组件 |
| publication | 新内容或新名称对该 filesystem namespace 中其他观察者变得可见的状态转换 |

除非特别写明 Host physical/diagnostic path，本文中的“绝对路径”“根”“路径输出”均指 owning
`LocalFileSystem` 的 namespace，而不是 Rooted 背后的 Host 路径。

Qubit 依赖中，`qubit-atomic` 当前使用本地路径 `../rs-atomic`；已发布的
`qubit-operation`、`qubit-io`、`qubit-budget`、`qubit-redact` 等依赖来自 crates.io。

## 1. 定位

`qubit-local-files` 是一个同步、原生、面向应用的本地文件系统能力层。它直接使用
`std::path::Path`、`PathBuf`、`OsStr` 和操作系统文件 API，向以下调用方提供一致的
本地文件系统模型：

- 直接构建本地应用的业务代码；
- `qubit-fs-local` 等 provider adapter；
- 需要 Rooted authority、可靠 publication、临时资源、递归遍历或结构化失败状态的库。

它不是 `std::fs` 的简单重命名，也不是 `qubit-fs` 的重复实现。它负责把跨平台本地
文件系统中容易出错的部分——authority、路径解析、symlink、原子发布、持久性、部分成功
和资源所有权——收敛成一个可预测的对象模型。

## 2. 设计原则

### 2.1 对象状态显式可见

`LocalFileSystem` 是有状态对象。Rooted 实例持有自己的虚拟当前目录；Host 实例按需读取
进程当前目录。每个实例持有默认操作 Options 和默认 symlink 策略。调用方可以在应用初始化阶段完成配置，之后通过普通实例方法执行操作，无需
反复传递相同参数。

对象状态必须可查询；库不得在调用方不可见的位置叠加另一套默认 Options 或资源限制。

### 2.2 调用方拥有策略决定权

资源安全策略属于调用方。深度、条目数、字节数、打开句柄数、deadline 和重试次数等预算
由调用方通过操作 Options 提供，一般操作的初始资源预算不限制。authority 打开时固定的解析约束
属于共享 authority 限制，子 authority 会继承且只能收紧；实例默认选项和单次操作预算仍不共享。
唯一局部例外是 staged-directory
owner-access policy 收集：`LocalListOptions::max_entries` 为 `None` 时，默认最多收集 256 个子项，root
不计入子项；超限会在权限 mutation 前以 `ResourceLimit` 失败。显式额度会替换 256 默认值，可以调高或调低，
不会与 256 取较小值。调高额度可能同时保留更多 identity 和管理句柄。最小配置示例：

```rust
let limits = qubit_local_files::options::LocalListOptions::new().with_max_entries(512);
```

详见[owner access policy 指南](user_guide.zh_CN.md#有界解析与安全策略)。

owner-access 操作中的 `LocalListOptions::deadline` 约束完整树遍历及操作中明确执行的检查点，
不保证整个权限转换有硬性最长耗时：原生权限修改循环可能先完成当前工作，再检查 deadline。错误会
报告已经发生的权限变更所对应的 access state。请求的文件同步沿用同一 deadline，并在自身操作检查点检查。

库仍负责：

- 验证调用方提供的 Options；
- 在达到显式预算时返回结构化错误；
- 防止内部逻辑循环；
- 正确映射操作系统自身的资源错误。

### 2.3 一个文件系统只有一个路径坐标系

每个 `LocalFileSystem` 都有自己的 namespace 坐标系。Rooted 还有实例虚拟当前目录；
Host 使用进程全局当前目录。Rooted 只有一个虚拟根；Host 使用操作系统的 native root 集合。
绝对路径从其对应 namespace root 开始，Host 绝对路径不读取 PWD；相对路径从操作开始时
捕获的对应当前目录开始。Rooted 文件系统对调用方表现为独立的虚拟文件系统，而不是
要求调用方传入特殊的 root-relative 路径。

### 2.4 Authority 来自句柄，不来自字符串

Rooted 的权限边界由构造时打开的目录 descriptor/handle 决定。诊断用 Host 路径不是
authority。实现不得依靠 `canonicalize` 后的字符串前缀比较证明 containment。

### 2.5 词法语义由库定义，真实解析交给操作系统

库绑定 Host 路径时保留原生 `.`/`..` 解析顺序，对 Rooted 定义 PWD 和虚拟根的词法规范化；实际目录访问、symlink、
reparse point、权限和文件身份尽量使用操作系统的 descriptor/handle-relative 原语。

### 2.6 部分成功必须结构化

copy、rename、writer commit 和 temp persist 可能在 namespace 已改变后失败。它们必须返回
带状态的专用 failure，不能压缩成 `Result<(), io::Error>`。递归 create/delete 的部分成功
至少必须通过稳定的 `PublicationIncomplete` kind 和失败路径表达，不得伪装成未发生修改。

### 2.7 原生路径必须无损

公共 API 使用 native `Path`/`OsStr`，保留 Unix 非 UTF-8 byte 和 Windows native code
unit。只有明确用于跨层传输的 codec 才转换成 canonical UTF-8 text，禁止 lossy 转换。

### 2.8 基础库只提供必要机制

本库不内置应用认证、用户授权、租户策略或全局线程同步。Local filesystem 的实际身份来自
进程和操作系统；更高层的认证授权由调用方或 provider 层完成。

## 3. 目标与非目标

### 3.1 目标

1. 使用同一个 `LocalFileSystem` 类型提供 Host 和 Rooted 文件系统。
2. 提供虚拟绝对路径、实例 PWD 和安全的相对路径语义。
3. 提供可配置、可观察的实例默认 Options，并允许单次完整替代。
4. 使用可靠的 Unix descriptor 和 Windows handle 原语保持 Rooted containment。
5. 为读取、写入、遍历、复制、重命名、临时资源和 capability 查询提供一致入口。
6. 在成功和失败结果中保留原子性、持久性、发布状态和部分统计。
7. 让 `qubit-fs-local` 只负责抽象层转换，不重复平台文件系统算法。

### 3.2 非目标

- 定义 URI、provider registry 或远程文件系统协议；
- 依赖或公开 `qubit_fs::Path`、`FsError`、`FileResource`；
- 绕过操作系统账户权限；
- 自动替调用方选择业务资源预算；
- 提供内核原生异步文件 I/O；`async` facade 在有界 worker 上运行阻塞文件操作；
- 保证底层文件系统或硬件已经真正持久化超过操作系统所能证明的范围；
- 在不受信任并发者可任意替换同名条目的目录中消除所有 TOCTOU 风险；
- 默认阻止 mount/device 边界；需要同设备隔离的调用方必须提供更高层策略。

## 4. 依赖边界

```text
直接使用本地文件系统的应用
              │
              ▼
       qubit-local-files
              ▲
              │ native Path / options / outcomes / errors
       qubit-fs-local
              ▲
              │ FileSystemSpi
          qubit-fs
```

`qubit-local-files` 依赖 `qubit-io` 定义字节流协议，但不依赖 `qubit-fs`。所有 Unix、Windows 和其他平台差异
都封装在本 crate 内；adapter 不复制 path codec、symlink traversal、publication 或
Rooted containment 实现。

## 5. 核心对象模型

### 5.1 LocalFileSystem

概念上的内部结构如下：

```text
pub struct LocalFileSystem {
    // 构造后不可变，可由 clone 和已打开资源共享。
    authority: Arc<LocalAuthorityCore>,

    // 每个实例独立，clone 时形成快照。
    current_directory: PathBuf,
    symlink_policy: LocalSymlinkPolicy,
    default_read_options: LocalReadOptions,
    default_write_options: LocalWriteOptions,
    default_list_options: LocalListOptions,
    default_copy_options: LocalCopyOptions,
    default_create_directory_options: LocalCreateDirectoryOptions,
    default_delete_options: LocalDeleteOptions,
    default_rename_options: LocalRenameOptions,
    default_temp_file_options: LocalTempFileOptions,
    default_temp_directory_options: LocalTempDirectoryOptions,
}
```

这只是职责划分，不要求源码把所有字段写在一个文件中。关键不变量是：

- authority 与能力快照不可变；
- 打开 authority 时固定的解析限制和校验策略不可变，子 authority 会继承且只能收紧；
- PWD 和默认策略属于具体实例；
- 默认 Options 不放入共享 `Arc`；
- 对一个 clone 的配置修改不影响其他 clone；
- 不存在额外的实例级 walk/copy hard cap；
- 不存在第二套同时参与操作的 Rooted authority。

### 5.2 LocalAuthorityCore

`LocalAuthorityCore` 承担资源和平台 authority 生命周期，并保留打开 authority 时固定的不可变解析限制与校验策略；
子 authority 会继承且只能收紧这些约束。实例默认选项和单次操作预算不属于共享 core。

- namespace kind：Host 或 Rooted；
- Rooted 的唯一根 descriptor/handle；
- 非权威诊断 root；
- capability snapshot；
- authority 级文件系统客观限制；
- 已打开资源需要共享的私有平台状态。

Options、PWD、单次操作预算和业务认证不属于 authority core。

### 5.3 构造

```text
impl LocalFileSystem {
    pub fn host() -> LocalResult<Self>;
    pub fn rooted(root: &Path) -> LocalResult<Self>;
}
```

`host()` 不读取或保存进程当前目录。即使进程 PWD 暂时不可读取，Host filesystem 仍可构造，
且绝对路径操作仍可执行。只有查询 PWD 或绑定相对路径的操作才读取进程 PWD，并在读取失败时
返回带有实际 operation 和输入 path 的结构化错误。

`rooted(root)` 中的 `root` 是一次性的 Host native path，用来打开 Rooted authority；它
可以是 Host 绝对或相对路径。若为相对路径，构造时基于进程当前目录解析并打开。成功后：

- 虚拟根为 `/`；
- 初始 PWD 为 `/`；
- 后续操作路径全部属于虚拟 namespace；
- 构造参数的 Host 路径只保留为诊断信息。

只有在当前 target 上能够建立本文规定的根 authority 和 containment 语义时，`rooted()`
才成功；缺少这组基础原语时返回 `Unsupported`。原子 replace、durability 等可选能力不阻止
构造，而由 capability snapshot、Options requirement 和具体 operation outcome 表达。

公共设计不使用独立 Builder。构造 authority 后，通过 `&mut self` setter 配置实例。

## 6. LocalFileSystem 公共 API

### 6.1 状态与能力

```text
impl LocalFileSystem {
    pub fn scope(&self) -> LocalFileSystemScope;
    pub fn current_directory(&self) -> LocalResult<PathBuf>;
    pub fn set_current_directory(&mut self, path: &Path) -> LocalResult<()>;

    pub fn symlink_policy(&self) -> LocalSymlinkPolicy;
    pub fn set_symlink_policy(
        &mut self,
        policy: LocalSymlinkPolicy,
    ) -> LocalResult<()>;

    pub fn diagnostic_root(&self) -> Option<&Path>;
    pub fn capabilities(&self) -> LocalFileSystemCapabilities;
    pub fn limits(&self) -> LocalFileSystemLimits;
    pub fn limits_at(&self, path: &Path) -> LocalResult<LocalFileSystemLimits>;
    pub fn space_at(&self, path: &Path) -> LocalResult<LocalFileSystemSpace>;
}
```

Host 的 `set_current_directory()` 直接委托 `std::env::set_current_dir()`：native 调用成功即
成功，失败即映射原始错误，不额外读取或预验证 PWD。它修改进程全局状态，因此所有 Host
实例和进程内其他代码都可观察到变化。Rooted 的同名方法仍先规范化路径、在 authority 中
解析、确认存在且为目录，全部成功后才替换实例虚拟 PWD；失败时对象状态不变。

`set_symlink_policy()` 必须在修改前验证 scope 支持。Rooted 不接受
`FollowAcrossScope`；失败时原策略不变。

### 6.2 默认 Options getter/setter

每种由 `LocalFileSystem` 直接执行的可配置操作都有 getter 和 setter：

```text
impl LocalFileSystem {
    pub fn default_read_options(&self) -> &LocalReadOptions;
    pub fn set_default_read_options(
        &mut self,
        options: LocalReadOptions,
    ) -> LocalResult<()>;

    pub fn default_write_options(&self) -> &LocalWriteOptions;
    pub fn set_default_write_options(
        &mut self,
        options: LocalWriteOptions,
    ) -> LocalResult<()>;

    pub fn default_list_options(&self) -> &LocalListOptions;
    pub fn set_default_list_options(
        &mut self,
        options: LocalListOptions,
    ) -> LocalResult<()>;

    pub fn default_copy_options(&self) -> &LocalCopyOptions;
    pub fn set_default_copy_options(
        &mut self,
        options: LocalCopyOptions,
    ) -> LocalResult<()>;

    pub fn default_create_directory_options(
        &self,
    ) -> &LocalCreateDirectoryOptions;
    pub fn set_default_create_directory_options(
        &mut self,
        options: LocalCreateDirectoryOptions,
    ) -> LocalResult<()>;

    pub fn default_delete_options(&self) -> &LocalDeleteOptions;
    pub fn set_default_delete_options(
        &mut self,
        options: LocalDeleteOptions,
    ) -> LocalResult<()>;

    pub fn default_rename_options(&self) -> &LocalRenameOptions;
    pub fn set_default_rename_options(
        &mut self,
        options: LocalRenameOptions,
    ) -> LocalResult<()>;

    pub fn default_temp_file_options(&self) -> &LocalTempFileOptions;
    pub fn set_default_temp_file_options(
        &mut self,
        options: LocalTempFileOptions,
    ) -> LocalResult<()>;

    pub fn default_temp_directory_options(
        &self,
    ) -> &LocalTempDirectoryOptions;
    pub fn set_default_temp_directory_options(
        &mut self,
        options: LocalTempDirectoryOptions,
    ) -> LocalResult<()>;
}
```

setter 在应用初始化阶段尽早验证结构、scope 和已知 capability 约束。操作入口仍需验证，
因为显式 Options 可以绕过实例默认值，运行时 filesystem 能力也可能依目标路径变化。

### 6.3 操作双入口

普通入口使用对应的实例默认值。直接读取覆盖入口
`open_reader_with_options` 和 `read_prefix_with_options` 使用传入的完整
`LocalReadOptions`。对于 `open_observed_reader`、`read_all_with_options` 和
`read_text_with_options`，存在嵌套 `LocalReadOptions` 时完整替代 `defaults.read`，缺少时继承它。
Snapshot builder 自行构造 `LocalReadOptions::new()`，不继承 `defaults.read`。其它操作对应的
`*_with_options` 入口使用传入的完整 Options：

```text
impl LocalFileSystem {
    pub fn metadata(&self, path: &Path) -> LocalResult<LocalFileMetadata>;

    pub fn open_reader(&self, path: &Path) -> LocalResult<LocalFileReader>;
    pub fn open_reader_with_options(
        &self,
        path: &Path,
        options: &LocalReadOptions,
    ) -> LocalResult<LocalFileReader>;

    pub fn read_prefix(
        &self,
        path: &Path,
        max_bytes: usize,
    ) -> LocalResult<Vec<u8>>;
    pub fn read_prefix_with_options(
        &self,
        path: &Path,
        max_bytes: usize,
        options: &LocalReadOptions,
    ) -> LocalResult<Vec<u8>>;

    pub fn open_writer(&self, path: &Path) -> LocalResult<LocalFileWriter>;
    pub fn open_writer_with_options(
        &self,
        path: &Path,
        options: &LocalWriteOptions,
    ) -> LocalResult<LocalFileWriter>;

    pub fn list(&self, path: &Path) -> LocalResult<LocalDirectoryWalker>;
    pub fn list_with_options(
        &self,
        path: &Path,
        options: &LocalListOptions,
    ) -> LocalResult<LocalDirectoryWalker>;

    pub fn copy(&self, source: &Path, destination: &Path) -> LocalCopyResult;
    pub fn copy_with_options(
        &self,
        source: &Path,
        destination: &Path,
        options: &LocalCopyOptions,
    ) -> LocalCopyResult;

    pub fn create_directory(
        &self,
        path: &Path,
    ) -> LocalResult<LocalCreateDirectoryOutcome>;
    pub fn create_directory_with_options(
        &self,
        path: &Path,
        options: &LocalCreateDirectoryOptions,
    ) -> LocalResult<LocalCreateDirectoryOutcome>;

    pub fn delete_file(&self, path: &Path) -> LocalResult<LocalDeleteOutcome>;
    pub fn delete_file_with_options(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
    ) -> LocalResult<LocalDeleteOutcome>;

    pub fn delete_directory(
        &self,
        path: &Path,
    ) -> LocalResult<LocalDeleteOutcome>;
    pub fn delete_directory_with_options(
        &self,
        path: &Path,
        options: &LocalDeleteOptions,
    ) -> LocalResult<LocalDeleteOutcome>;

    pub fn rename(&self, source: &Path, destination: &Path)
        -> LocalRenameResult;
    pub fn rename_with_options(
        &self,
        source: &Path,
        destination: &Path,
        options: &LocalRenameOptions,
    ) -> LocalRenameResult;

    pub fn create_temp_file(&self) -> LocalResult<LocalTempFile>;
    pub fn create_temp_file_with_options(
        &self,
        options: &LocalTempFileOptions,
    ) -> LocalResult<LocalTempFile>;

    pub fn create_temp_directory(&self) -> LocalResult<LocalTempDirectory>;
    pub fn create_temp_directory_with_options(
        &self,
        options: &LocalTempDirectoryOptions,
    ) -> LocalResult<LocalTempDirectory>;
}
```

Options 继续按引用传入，允许调用方复用。无 Options 的 metadata、capability 和 space 查询
不制造多余的 `*_with_options` 形式。

## 7. Options 与默认值

### 7.1 完整替代规则

普通方法使用对应的实例默认 Options。`open_reader_with_options` 和
`read_prefix_with_options` 使用传入的完整 `LocalReadOptions`。对于
`open_observed_reader`、`read_all_with_options` 和 `read_text_with_options`，存在嵌套
`LocalReadOptions` 时完整替代 `defaults.read`，缺少时继承它。Snapshot builder 自行创建
`LocalReadOptions::new()`，不继承 `defaults.read`。其它操作的 `*_with_options()` 使用显式 Options：

```text
direct_operation_options = explicit_options.unwrap_or(instance_default_options)
```

不同 Options 值之间不得逐字段隐式合并，不得在显式 Options 外再套实例 hard cap，也不得偷偷选择
两者中更小的资源限制。组合读取未提供嵌套读取配置时继承 `defaults.read`；通过
`LocalReadAllOptions::new().with_read_options(LocalReadOptions::new())` 显式设置嵌套值，会完整替代
它并清除 `open_retry_timeout` 等字段，同时保留 `LocalReadAllOptions` 的其它字段。

链接策略优先级为：外层显式策略、选中的嵌套 `LocalReadOptions.symlink_policy`、filesystem
实例策略。Rooted 在 I/O 前拒绝 `FollowAcrossScope`。目录子 handle 的拒绝组件名称取自身与父
handle 拒绝集合的并集；子 handle 不能解除父级限制，包括以 `open_directory(".")` 打开时。该策略只筛选绑定输入及解析路径时遇到的组件；递归列表和复制仍可能发现并复制被拒绝名称。它不是私有子树边界，也不提供并发重命名隔离。

如果调用方需要“默认值基础上的单次修改”，必须显式复制：

```text
let options = filesystem
    .default_copy_options()
    .clone()
    .with_conflict(LocalCopyConflictPolicy::Overwrite);

filesystem.copy_with_options(source, target, &options)?;
```

这种组合在调用点可见、可审查、可测试。

`symlink_policy_override: None` 表示继承 filesystem 的 symlink policy，是该字段公开定义
的取值语义，不是两个 Options 对象的合并。

### 7.2 初始语义默认值

构造后的实例可以直接使用，初始默认值以避免意外破坏为原则：

| Options | 初始语义 |
| --- | --- |
| `LocalReadOptions` | 不重试打开 |
| `LocalWriteOptions` | `CreateNew`、不创建父目录、原子性 `Preferred`、持久性 `NotRequired` |
| `LocalListOptions` | 非递归、继承 symlink policy、`FailFast` |
| `LocalCopyOptions` | 冲突失败、类型冲突失败、不保留 metadata、`Auto` source、不创建父目录、原子性 `Preferred`、持久性 `NotRequired` |
| `LocalCreateDirectoryOptions` | 非递归、已存在时报错 |
| `LocalDeleteOptions` | 非递归、不存在时报错 |
| `LocalRenameOptions` | 不覆盖、持久性 `NotRequired` |
| `LocalTempFileOptions` | parent 为 PWD、默认名称格式、不创建父目录 |
| `LocalTempDirectoryOptions` | parent 为 PWD、默认名称格式、不创建父目录 |

### 7.3 资源预算默认值

一般操作的下列预算使用 `Option` 表达，初始值为 `None`：

- walk/copy 最大深度；
- 最大条目数；
- 最大累计名称字节数；
- copy 最大字节数；
- 最大同时打开目录数；
- 操作 deadline；
- temp 名称最大尝试次数。

`None` 表示调用方未设置该预算。唯一局部例外是 staged-directory owner-access policy 收集：
此时 `max_entries=None` 使用最多 256 个子项的安全默认值，root 不计数；显式额度替换该默认值，而不是
与 256 取较小值。收集会在任何权限 mutation 前完成，超限返回 `ResourceLimit` 且不改变权限。调高额度
可能同时保留更多 identity 和管理句柄。此例外不改变其他操作的默认预算。若操作系统自身返回句柄、路径或
空间上限错误，仍映射成相应结构化错误。

`LocalDirectoryReopenPolicy` 只有在调用方设置 `max_open_directories` 时才决定达到预算后的
行为；没有显式预算时，库不使用固定的 64-handle 阈值改变遍历策略。

`open_retry_timeout` 是是否启用库级重试的显式授权，不是操作总预算：`None` 表示只执行
初始 open，`Some(Duration::ZERO)` 也只允许初始尝试，正值允许在该 monotonic 时间窗内重试。
它不改变操作系统单次 open 自身的 blocking 与错误语义。

在 Unix 上，重试窗口用于非阻塞 open 返回租约冲突的情况；其它错误不会重试。重试循环会在操作
返回前结束或决定不再重试；该期限不会中断已经开始的单次系统调用，调用自身仍保留原有阻塞与错误语义。在非 Unix Host
实现中，无论重试窗口为正值还是零值，都只尝试打开一次，因为该平台路径不提供此 Unix 冲突重试
机制。所有平台的零值也只执行初始尝试。

### 7.4 Options 的职责

- `LocalReadOptions`：打开重试窗口；
- `LocalWriteOptions`：写入模式、元数据策略、父目录创建、原子性、持久性、打开重试；
- `LocalListOptions`：递归、symlink override、深度、条目、名称内存、deadline、打开目录、
  reopen 和错误策略；
- `LocalCopyOptions`：冲突、类型冲突、metadata、symlink override、source mode、父目录、
  原子性、持久性、深度、条目、字节、打开目录和 deadline；
- `LocalCreateDirectoryOptions`：递归与 exists-ok；
- `LocalDeleteOptions`：递归、missing-ok，以及深度、已发现条目数、待处理路径字节数和 deadline；
- `LocalRenameOptions`：overwrite 与 durability；
- `LocalTempFileOptions` / `LocalTempDirectoryOptions`：parent、prefix、suffix、名称尝试预算和
  父目录创建；目录 Options 还保留 `LocalTempCleanupLimits`，供显式 cleanup 与 Drop 使用；
- `LocalPersistOptions`：overwrite、父目录创建与 durability。

`LocalPersistOptions` 属于已经创建的临时资源。临时资源通常只 persist 一次，因此它不进入
`LocalFileSystem` 的实例默认 Options；`persist(target)` 使用安全初始值，
`persist_with(target, options)` 使用显式完整值。

临时文件的 durable persist 在发布前同步文件内容，并在发布后同步目标父目录以及本次新建的
父目录链；只有两部分都完成时 outcome 才报告 `durable = true`。临时目录允许调用方直接在
目录树内创建任意后代，库无法证明所有后代内容都已同步，因此
`LocalDurabilityRequirement::Required` 必须在 namespace 变更前返回
`RequirementNotMet`，`Preferred` 可以继续发布但不得报告完整 durability。

### 7.5 Options 值语义与时间语义

list/copy/delete 提供 `tighten_resource_limits(self, ceilings: &Self) -> Self`。
各项限制取较小值，`None` 视为无上限，0 保持为有效的数值输入；非资源行为全部保留
接收者的值。该方法是显式纯值变换，不执行 I/O 或校验，也不改变 `*_with_options`
完整替换默认值的契约。list 收紧 depth/entries/open directories/seen-name bytes/deadline，
copy 收紧 depth/entries/bytes/open directories/deadline，delete 收紧
depth/entries/pending-path bytes/deadline，不重新启动计时。fs-local 先构造请求行为，
再应用 provider 上限；过滤后返回条目数与原生 walker 条目数仍分别计算。

Options 是拥有数据的普通值类型：字段私有、提供只读 getter 和消费 `self` 的 `with_*`
组合方法，并至少实现 `Clone`、`Debug` 和 `Default`。存在无参数 `new()` 时，它必须与
`Default::default()` 产生同一组初始语义；要求必要语义参数的构造函数可以保留参数。
Options 不保存 filesystem 引用，也不在后台读取全局配置。

名称为 `deadline` 的字段在公共类型中使用 `Duration`，含义是从 operation 入口被调用时
开始计算的最长经过时间；实现把它转换为 monotonic clock deadline，不得使用可回拨的
wall clock。Walker 的计时从 `list()` 创建 walker 时开始，而不是第一次调用 `next()` 时
开始。Open retry timeout 从第一次 open 尝试开始计算。

复制 deadline 是合作式的分块边界：实现会在每个 bounded read/write chunk 前后检查 monotonic
clock，因此可限制继续推进 I/O，但不会把已进入内核的单次系统调用误写成可强制取消。
对固定目录句柄，复制 deadline 还覆盖源、目标路径解析和父目录预检；解析采用复制 deadline 与句柄 binding deadline
中较紧的期限。命名空间尚未改变时返回 `Unchanged`，进入后端后的错误保留其部分发布事实。

所有 `Option` 预算都必须同时提供清除方法，例如 `without_max_entries()`；调用方因此可以从
实例默认 Options clone 后，显式恢复为无限制。`with_*` 不执行 I/O；依赖 scope、目标 mount
或多个字段组合的校验由 filesystem setter 或 operation 入口完成。

## 8. Namespace、虚拟根与 PWD

### 8.1 统一调用模型

Host 和 Rooted 的绑定基准一致，点组件的解释方式不同：

- namespace-absolute path 从该 filesystem 的根开始；
- 同步 Host relative path 从操作开始时捕获的进程 PWD 开始；
- Rooted relative path 从实例虚拟 PWD 开始；
- `.` 表示 PWD；
- 空路径 `""` 也表示 PWD；
- Rooted 的 `..` 词法返回一层，不得越过虚拟根；Host 保留 `.`/`..`，由原生解析决定访问对象。

例如 Unix 上 `a/link -> ../b/inner`，Host 的 `a/link/../config` 访问 `b/config`，
Rooted 的同一调用者路径则词法折叠为 `a/config`。Host 的 `missing/../config` 在
`missing` 不存在时失败；Unix `/..` 按原生根目录行为处理。Windows 以 native/std
结果为准，仍拒绝 `C:foo` 等 drive-relative 输入。

Host 首次打开目录时，Unix `/..` 作为原生根的父级仍绑定到 `/`；固定目录
handle 和 Rooted authority 对 `..` 继续拒绝越界。

Rooted PWD 始终保存为规范化的 namespace-absolute `PathBuf`，不随进程
`set_current_dir()` 变化。Host 不保存 PWD；`current_directory()` 每次读取进程状态并返回
owned `PathBuf`。

`AsyncLocalFileSystem::host(executor)` 会在 facade 构造时捕获一次进程 cwd，之后的相对请求都以该目录为基准。
`LocalFileSystem::into_async(executor)` 不读取或保存 cwd；通过它得到的 facade 提交相对 Host 路径时会以
`AuthorityNotCaptured` 拒绝。若调用方要明确选择并固定位置，应传入绝对路径。

### 8.2 Rooted 映射

```text
let filesystem = LocalFileSystem::rooted(Path::new("/srv/app"))?;
```

对该对象：

| 虚拟路径 | Host 侧概念位置 |
| --- | --- |
| `/` | `/srv/app` |
| `/etc/hosts` | `/srv/app/etc/hosts` |
| `/var/data/a.txt` | `/srv/app/var/data/a.txt` |

“概念位置”只帮助理解；实际授权和访问从打开的 root handle 执行，不通过
`diagnostic_root.join(virtual_relative_path)` 完成。

Rooted 操作入口不存在“Host absolute path”分支。即使输入文本看起来等于或位于
`diagnostic_root()` 下，它仍按虚拟 absolute path 解释；例如输入 `/srv/app/log` 表示虚拟
`/srv/app/log`，概念位置是 Host `/srv/app/srv/app/log`。Windows drive、UNC 和 device
prefix 不属于 Rooted 虚拟路径语法，必须返回 `InvalidPath`，不能借此选择另一个 authority。

### 8.3 Host 绑定与 Rooted 规范化

Host 仅绑定绝对基准，保留原生路径字节、内部点组件和目录意图，不进行词法折叠。
默认 Host metadata 直接查询最终路径，不逐级 lstat/canonicalize；`Reject` 仍检查真实
经过的组件，包括 `link/..`。Rooted 每次操作在任何 namespace I/O 前执行以下步骤：

1. 仅当输入为相对路径时，捕获进程 PWD（Host）或复制实例虚拟 PWD（Rooted）；
2. absolute input 以 namespace 根为初始 component stack；
3. relative input 以 PWD components 为初始 stack；
4. normal component 入栈；
5. `.` 和空 component 不改变 stack；
6. `..` 弹出一层；若 stack 已在根则返回 `InvalidPath`；
7. 产生规范化的 namespace-absolute path；
8. Rooted 再把虚拟 root 后的 components 交给 root handle-relative 平台层。

解析必须使用 `std::path::Component` 和原生 `OsStr`，不能先把路径转成 UTF-8 字符串再按
`/` 分割。

示例，PWD 为 `/`：

```text
""                  -> "/"
"."                 -> "/"
"a/./b"             -> "/a/b"
"a/../b"            -> "/b"
".."                -> InvalidPath
"a/./.././../b"     -> InvalidPath
```

PWD 为 `/work/project`：

```text
"data.db"           -> "/work/project/data.db"
".."                -> "/work"
"../../tmp"         -> "/tmp"
"../../../tmp"      -> InvalidPath
"/tmp"              -> "/tmp"
```

路径预算作用于实际接收并解析该路径的层：

| 输入 | 解析与预算边界 |
| --- | --- |
| 普通 Rooted 操作，例如 `open_reader(Path::new("missing/../file"))` | 先对调用方路径进行词法规范化；操作可能不访问或计费 `missing`，直接打开 `file`。 |
| 传给 `rooted_with_options` 的 Host 原生构造路径，例如 `missing/../dir` | 按顺序遍历原生路径；必须先访问 `missing` 再处理 `..`，缺失时失败。Root-open 限制计量这条构造路径。 |
| 符号链接原始目标或固定目录 handle 解析的路径 | 对应解析器逐组件处理；不套用普通 Rooted 调用方路径折叠规则。 |

Rooted observed read 支持通过 `LocalObservedReadOptions` 设置有限预算。Host observed read 的有效解析预算
有限时（包括 path binding 提供的预算）返回 `Unsupported`；未设置有限预算的 Host 请求保持原行为。
这样不会把有界预检误称为实际 Host open 也受到了预算限制。

重复分隔符和末尾分隔符按平台 native `Path` 语义规范化，但尾部分隔符仍是目录限定；它在符号链接目标
和固定目录 reader 输入的解析、重绑定中必须保留，不能用合成 `.` 组件替代。NUL、无效 prefix 组合以及不能
无损表示的 native value 必须拒绝。

规范化器不能因为输出 `PathBuf` 相同就丢掉输入的目录意图。平台把末尾 separator、末尾
`.` 或其他形式解释为“最终对象必须是目录”时，resolver 必须在内部结果中保留
`directory_required`，直到具体 operation 完成类型检查。例如 file writer 不得把
`"missing/"` 规范化成 `"missing"` 后创建普通文件。重复 separator 只有在 native 语义确实
等价时才能折叠；Windows prefix/UNC separator 规则必须先由平台 component parser 识别。

### 8.4 双路径操作

copy 和 rename 只要任一输入为相对路径，就在操作开始时只捕获一次 PWD，source 与
destination 使用同一个快照解析；两个 Host 输入均为绝对路径时不读取 PWD。
任何一个路径解析失败时，不得进入底层 namespace 修改；专用 failure state 必须为
`Unchanged`。

### 8.5 set_current_directory

Rooted 的 `set_current_directory(path)` 使用与普通操作相同的 absolute/relative 和 root
escape 语义。它在旧虚拟 PWD 下解析输入，按 filesystem symlink policy 解析最终目标，确认
目标存在且为目录，最后一次性替换虚拟 PWD；`Reject` 策略下，最终目录是链接时失败。Host
setter 不执行这套预验证，而是直接修改进程 PWD。

PWD 是逻辑 namespace path，而不是额外的授权根。Rooted 的 authority 根始终不变。PWD
指向的条目若之后被重命名或删除，后续相对操作会按保存的逻辑路径重新解析，并可能返回
`NotFound`；需要稳定目录身份的调用方应使用已经打开的资源句柄。

### 8.6 Rooted 根操作

虚拟 `/` 是正常可寻址目录，但不得被移除或替换：

- metadata、list、limits、space 和 temp parent 可以使用 `/`；
- create-directory 对 `/` 按“目录已存在”处理；
- writer target、copy source/destination、delete、rename operand 和 persist target 不得是 `/`；
- 违反根保护规则返回 `InvalidPath`，不能依赖平台偶然报错。

### 8.7 Host 路径

Host authority 表示进程可见的本地 namespace。Unix absolute path 从 `/` 开始；relative
path 从操作开始时捕获的进程 PWD 开始。

Windows Host 保留 native drive/prefix 语义：

- fully-qualified drive path 可作为 absolute path；
- ordinary relative path 从操作开始时捕获的进程 PWD 开始；
- root-relative path 使用操作时进程 PWD 所在 volume；
- 拒绝 drive-relative 形式（如 `C:foo`），不依赖进程隐式 per-drive current-directory；
- Windows Host 路径转换不支持 UNC；device namespace 只有在平台层定义并实现完整
  authority 语义时才报告支持。

### 8.8 非 UTF-8 与名称边界

路径规范化只解释结构组件，不修改 normal component 的字节/code unit。Unix 非 UTF-8
名称和 Windows native 字符保持原值。`.`、`..`、root 和 prefix 是路径结构，不作为普通
文件名传递。

## 9. Symlink 与 reparse point

### 9.1 策略

```text
pub enum LocalSymlinkPolicy {
    Reject,
    FollowWithinScope,
    FollowAcrossScope,
}
```

- `Reject`：拒绝任何操作必须穿过的 symlink/reparse point；查看、删除或重命名链接 entry
  本身不属于“穿过”。
- `FollowWithinScope`：允许跟随，但解析结果必须留在当前 filesystem namespace 内。
- `FollowAcrossScope`：只适用于 Host；Rooted 配置该值返回 `InvalidOptions`。

Rooted 初始值为 `FollowWithinScope`；Host 初始值为 `FollowAcrossScope`。

### 9.2 链接目标路径

Host 链接目标按原生顺序解析。Rooted 链接目标在打开的权限内逐级处理：

- relative target 相对于链接所在目录；
- `.` 保持当前链接解析目录；
- `..` 返回一层，越过虚拟根返回 `InvalidPath`；
- Rooted 中的 absolute target 从虚拟 `/` 开始，而不是从 Host `/` 开始。

例如 Rooted authority 的 Host 锚点为 `/srv/app`，其中：

```text
/srv/app/link -> /etc
```

虚拟 `/link` 应解析到虚拟 `/etc`，也就是同一 authority 内的概念位置
`/srv/app/etc`，不能访问 Host `/etc`。

这项语义与 chroot namespace 一致。Linux 应优先使用能提供 `RESOLVE_IN_ROOT` 等保证的
原语；其他平台的 fallback 必须实现相同公开契约。

### 9.3 循环

symlink/reparse point 循环必须终止并返回结构化路径错误。实现优先使用操作系统循环错误或
底层对象 identity 检测。固定 expansion 数量不得成为调用方不可见的业务资源上限；平台
为单次路径解析施加的固有限制应作为平台 I/O/unsupported 事实报告。活动链接检测同时考虑 authority-relative
entry 坐标和 native identity，因此另一条路径上的硬链接符号链接与当前链接 inode 相同，本身不构成循环。
显式配置的 hop 限制仍然生效。

### 9.4 最终组件

最终 symlink 按操作性质处理，跨平台公开语义必须一致：

| 操作 | 最终 symlink/reparse point |
| --- | --- |
| `metadata` | 查看链接 entry 本身，不跟随 |
| `target_metadata` | 仅在策略允许时跟随最终链接；否则返回结构化错误 |
| `canonicalize` | 解析已存在路径并按策略跟随链接；Host 返回原生路径，Rooted 返回虚拟路径 |
| `list` 返回 entry | 返回链接 entry metadata；递归进入由策略决定 |
| `open_reader` | 按策略跟随内容目标；`Reject` 时失败 |
| writer `CreateNew` | 把链接视为已存在 entry，不跟随创建 |
| writer `Append` | 按策略跟随目标后追加 |
| writer `CreateOrReplace` | 按策略跟随目标并替换目标内容，保留链接 entry |
| `delete_file` | 删除链接 entry，不跟随最终目标，即使目标是目录 |
| `delete_directory` | 不跟随；最终 entry 是链接时返回类型错误 |
| `rename` | 移动或替换链接 entry |
| copy source | 复制链接 entry 本身 |
| copy destination | 替换 destination entry 本身 |
| temp persist target | 通过 rename 安装并替换 target entry 本身 |

某个平台无法可靠实现相同语义时必须返回 `Unsupported` 或 `RequirementNotMet`，不能静默
采用不同结果。

### Metadata 与 canonicalize 坐标

`metadata()` 查看最终条目，不跟随最终符号链接；`target_metadata()` 请求目标元数据，只有链接策略允许时才跟随。
`canonicalize()` 解析已存在的路径，并按策略跟随链接。策略拒绝、目标缺失、解析失败和原生 I/O 错误都会作为结构化错误返回。
Host 返回原生规范路径；Rooted 只返回虚拟绝对坐标，不暴露 Host 根目录。这两种结果都不是后续操作的权限凭据；
Rooted 的权限仍由保留的目录句柄和作用域约束。

## 10. Authority 与平台安全模型

### 10.1 Rooted 单一 authority

一个 Rooted `LocalFileSystem` 只打开一个根 authority。所有操作、capability/limit 探测、
walker、writer 和临时资源都从该 authority 或它的安全 duplicate 派生。

实现不得同时维护两个分别打开的 root 对象并让不同操作走不同对象。这样可以避免构造期间
root path 被替换时形成两个实际目录，也避免 operation contract 因内部 authority 状态而分叉。

### 10.2 诊断路径不是 authority

`diagnostic_root()` 返回构造时捕获的 Host absolute path snapshot：

```text
let filesystem = LocalFileSystem::rooted(Path::new("/srv/app"))?;
assert_eq!(filesystem.diagnostic_root(), Some(Path::new("/srv/app")));
```

Host filesystem 的 `diagnostic_root()` 返回 `None`，因为它没有单一 Host 根。相对 root
构造参数先按构造时进程 current directory 形成 Host absolute lexical snapshot；该值不承担
canonical containment 证明。

它只用于日志和调试。若该 Host path 后来被重命名、删除或替换，已打开 Rooted authority
仍指向原目录；实现不得重新打开 `diagnostic_root()` 继续操作。

资源的 `diagnostic_path()` 同样只是 Host 侧 best-effort hint，可能因 rename 过时。它不得
作为访问接口或权限凭据。需要把路径交给不理解虚拟 namespace 的外部程序时，应使用 Host
filesystem 创建资源，或者显式设计可信的 handle 传递；不得把 Rooted diagnostic path 当成
稳定授权路径。

Host 资源在能够形成 fully-qualified native path 时返回该路径。Rooted 资源可以基于
diagnostic root 与虚拟 components 形成 lexical hint；无法无损或无歧义映射时返回 `None`，
不得为了始终返回路径而使用 lossy conversion。

### 10.3 平台原语

Unix 实现优先使用：

- directory-fd-relative `openat`/`renameat`/`unlinkat` 等操作；
- `O_NOFOLLOW`、`AT_SYMLINK_NOFOLLOW` 等最终组件控制；
- Linux `openat2` 的 `RESOLVE_IN_ROOT`、`RESOLVE_BENEATH` 或等价组合；
- descriptor metadata 与 identity，而不是重新查找诊断路径。

Windows 实现使用：

- 已打开目录 handle；
- root-handle-relative name resolution；
- reparse-point-aware 打开和 metadata；
- file ID/volume identity；
- 能表达 no-replace、replace 和 durability 的 native primitive。

平台缺少可靠原语时不得退化成 `canonicalize` 后比较字符串前缀。无法满足完整 contract 的
操作返回 `Unsupported` 或 `RequirementNotMet`，并由 capability snapshot 准确反映。

### 10.4 词法层与操作系统层分工

库内手动逻辑只处理：

- 虚拟 root；
- absolute/relative input；
- PWD；
- `.`、`..` 和 root escape；
- native component shape；
- Options 和 operation preflight。

操作系统层处理：

- 目录项实际查找；
- symlink/reparse point 内容；
- case sensitivity 与 Unicode normalization；
- mount、hard link 和文件 identity；
- 权限、锁、共享模式和 native I/O；
- 原子 rename/replace 和 sync。

### 10.5 Mount 与 hard link

Rooted 保证 namespace path 不越过打开的根，不默认保证所有后代位于同一个 device。根下的
mount point 仍是根 namespace 的后代。需要禁止跨 device 的调用方应在更高层依据 metadata
或未来明确的 operation option 实现。

Hard link 可以让根内 entry 与根外 entry 指向同一 inode/file ID，但操作仍从根内 name
执行。Copy 和 overwrite 必须检测 source/target hard-link alias，避免把 source 作为 target
覆盖。

## 11. 通用操作数据流

每个 `LocalFileSystem` 操作遵循相同阶段：

1. 捕获 symlink policy、所选 Options，以及路径绑定实际需要的 PWD snapshot；
2. 选择实例默认 Options 或显式完整 Options；
3. 验证 Options 与已知 capability；
4. 将 Host 输入绑定为 namespace-absolute path，对 Rooted 输入作虚拟词法规范化；
5. 在任何破坏性 I/O 前完成可证明的 preflight；
6. 通过 Host 或 Rooted authority 执行 native operation；
7. 把结果、资源路径和错误上下文转换成虚拟 namespace path；
8. 返回 actual atomicity、durability、publication state 和 partial statistics。

两路径操作在步骤 1 只捕获一次状态。已经打开的 Reader、Writer、Walker 和 temp resource
持有自己的路径/authority snapshot，后续不读取原 `LocalFileSystem` 的可变配置。

## 12. 路径输出契约

### 12.1 主路径都是可复用的虚拟绝对路径

任何名为 `path()`、`root()`、`source_path()`、`target_path()` 或 `staging_path()` 的公开
资源身份路径都使用 owning filesystem 的 namespace-absolute 坐标：

- Rooted：以虚拟 `/` 开始；
- Unix Host：以 Host `/` 开始；
- Windows Host：使用稳定 fully-qualified native absolute form。

这些路径可以直接传回同一个 filesystem，不依赖当前 PWD。

### 12.2 Directory entry

`LocalDirectoryEntry` 同时提供：

```text
impl LocalDirectoryEntry {
    pub fn path(&self) -> &Path;
    pub fn relative_path(&self) -> &Path;
    pub fn diagnostic_path(&self) -> Option<&Path>;
    pub fn metadata(&self) -> &LocalFileMetadata;
}
```

例如 `list("/assets")` 产生 `/assets/icons/add.png`：

```text
path()            = "/assets/icons/add.png"
relative_path()   = "icons/add.png"
diagnostic_path() = Host 侧 best-effort hint（若可得）
```

`path()` 用于再次调用 filesystem；`relative_path()` 用于相对 walker root 的过滤、显示或
层级计算。

### 12.3 Temp 与 publication path

`LocalTempFile::path()`、`LocalTempDirectory::path()`、persist outcome target 和 copy failure
staging path 都返回虚拟绝对路径。内部 authority-relative representation 不作为公共
Path 泄漏。

## 13. Metadata、能力与读取

### 13.1 Metadata

`metadata(path)` 返回最终 entry 自身的 normalized metadata，不跟随最终 symlink。返回的
`LocalFileMetadata` 至少表达：

- `LocalFileKind`；
- 文件长度；
- `LocalFilePermissions`；
- 平台可可靠获取的时间信息；
- 操作需要的 identity/device 信息通过私有或明确扩展字段保留。

`target_metadata(path)` 查询最终目标；只有当前策略允许时才跟随最终链接。`canonicalize(path)` 按同一策略解析已存在路径。
Host 返回原生规范路径，Rooted 返回虚拟绝对路径并继续受保留 root authority 限制。它们都不是后续原生操作的授权令牌。

不存在以 `Option` 表示“没找到”的隐式查询；NotFound 使用结构化错误。应用需要 exists 时
可以依据 `LocalFileErrorKind::NotFound` 明确处理。

### 13.2 Reader

`LocalFileReader` 拥有已打开 native file，实现 `qubit_io::ByteInput`（由 `qubit_io::Input<Item = u8>` 自动实现）和
`std::io::Seek`，并允许读取与同一 handle
对应的 metadata。打开成功后路径 rename、PWD 变化或 diagnostic root 变化不重定向 reader。

`read_prefix(path, max_bytes)` 最多读取 `max_bytes`，不会把整个文件隐式载入内存。`max_bytes`
是该方法的业务参数，不是隐藏资源限制。

`LocalObservedReadOptions::with_path_binding` 会保留打开名称的父目录 authority 链，供
`LocalObservedReader::verify_path_binding()` 返回 `Unchanged`、`Changed` 或 `Missing`。
这些都是成功验证结果；未启用绑定时调用该方法返回 `InvalidState`。Windows Host 无法提供
此绑定，会返回 `Unsupported`。检查只代表当时的路径观察，不会锁定名称，也不保证内容不变；
对象 identity 不定义内容版本。复核会在保留的 authority 和解析合同下重新解析原名称。路径绑定的解析预算
会与外层 filesystem 或 directory handle 的限制取较严格值，不能放宽外层限制。外层合同包含 authority core
保留的解析约束。祖先数量、保留路径字节数、解析预算和协作式 deadline 限制绑定开销。

打开重试只在 `LocalReadOptions` 明确提供窗口时发生。重试不得吞掉不可重试错误，也不得在
deadline 后继续。

### 13.3 Filesystem limits 与 space

`LocalFileSystemLimits` 描述底层 filesystem 的客观 path/name 限制，不是应用预算：

```text
pub enum SizeLimit {
    Maximum(u64),
    VariesByPath,
    Unknown,
}
```

Rooted 可以从已打开 authority 缓存稳定 snapshot；Host 的 `limits()` 在限制依路径变化时
返回 `VariesByPath`，`limits_at(path)` 针对规范化目标探测。

`LocalFileSystemSpace` 返回 capacity、free 和 calling identity available bytes；未知值为
`None`。Space 是动态观察，不缓存为长期保证。

## 14. Writer publication

### 14.1 模式

```text
pub enum LocalWriteMode {
    CreateNew,
    CreateOrReplace,
    Append,
}
```

- `CreateNew`：目标任何 entry 已存在都失败；
- `CreateOrReplace`：完整写入后替换目标内容；
- `Append`：直接修改已有 regular file。

`CreateNew` 是实例初始默认值，因为它不会意外覆盖已有数据。

元数据策略 `LocalWriteMetadataPolicy` 与目标身份检查相互独立。默认
`PreserveExisting` 保留平台现有协议：Unix 复制已实现的 owner/mode/ACL/xattr 等；
Windows Host 使用 `ReplaceFileW` 合并；Windows Rooted 只保留 portable permissions。
复制失败必须报错，不能静默退回 staging 元数据。显式 `UseStaging` 不读取旧文件内容或
复制旧元数据，Windows Host 改用不合并的原生替换。staging 创建时仍可能继承原生权限，
调用方选择此策略即接受目标访问控制可能变化。

两种策略都观察目标类型和身份，并在安装前复核；检查和安装不构成原子 compare-and-swap。
commit 先按策略应用元数据，再同步 staging、复核身份、安装、同步父目录。
元数据失败发生在发布前，父目录同步失败则可能为 `Published`。CreateNew 没有旧元数据
可复制，仍采用原子 no-replace 安装；Append 在两种策略下都直接写入。

暂存目录使用 `ReadOnlyCurrentUser` 转换权限时，普通用户 Linux 证据确认了 `file_sync` 的结果：
`NotRequired` 可以不做同步直接发布；同步失败时，`Preferred` 发布并报告 `file_synced = false`；
`Required` 保留 stage 且不发布。该证据不能证明 Windows 原生行为。权限策略只完成部分转换时，stage
仍由调用方持有，错误通过 `access_state()` 报告；库不承诺回滚整棵树。

在 Apple 平台发布只读目录树时，库临时赋予根目录所有者写权限以完成重命名，随后通过
保留的句柄恢复只读权限。已发布的根目录可能短暂可写；恢复失败时报告 `Published`，
访问状态为不确定。

### 14.2 生命周期与发布状态

`LocalFileWriter` 实现 `qubit_io::ByteOutput`（由 `qubit_io::Output<Item = u8>` 自动实现），同时承担 publication session。
标准 I/O 消费者可使用 `OutputRef::new(&mut writer).into_std_write()`；调用 `commit` 或
`abort` 前应先释放借用适配器。拥有型适配器可通过 `into_inner().commit()` 取回并提交
writer。适配器转换不会 flush、commit 或同步底层对象。`flush` 只转发到打开的流，不会发布
目标，也不提供 durable 同步。固有 `write_vectored` 方法保留原生向量 I/O 路径。

```text
pub enum LocalWriterState {
    Open,
    Committed,
    Aborted,
}

pub enum LocalWriteFailureState {
    NotPublished,
    Published,
    Indeterminate,
}
```

生命周期与 namespace 事实是两个维度。`Interrupted` 和 `WouldBlock` 允许重试；其他流错误
会禁止继续 write/flush/commit，但仍可 abort 清理。暂存写入失败保留 `NotPublished`；
追加写入在此前已成功写入字节时为 `Published`，否则为 `NotPublished`。提交阶段无法证明
最终 namespace 事实时仍报告 `Indeterminate`。向量 I/O 只委托一次 native 操作，允许短写，
调用方必须按返回字节数推进缓冲区。

### 14.3 Staged publication

`CreateNew` 和 `CreateOrReplace` 优先在 destination 同目录创建 private staging entry：

1. 写入 bytes；
2. flush 用户空间 buffer；
3. 按 durability requirement 同步 file data/metadata；
4. 通过 native rename/install 发布；
5. 按 requirement 同步 parent directory；
6. 返回实际 publication method、atomicity、durability 和 bytes written。

Required requirement 在无法满足时必须尽量于 namespace 修改前失败。若 publish 已完成但
parent sync 失败，commit failure state 为 `Published`，不能报告 `NotPublished`。通过预检的 staged
write 在安装后的同步仍可能失败并报告 `Published`，应检查类型化提交结果。Windows Host 与
Rooted 的普通非 append writer 若要求 Required durability，会在路径解析或创建父目录前返回
`RequirementNotMet`。Append 与条件 writer 保留各自独立的契约。

### 14.4 Append

Append 直接修改目标，不能满足 `LocalAtomicityRequirement::Required`。`Preferred` 可以降级
为 direct append，但 outcome 必须报告 `atomic = false`。abort 会结束会话，但不会回滚已追加的字节。
结果的生命周期状态为 `Aborted`；若此前写入过字节，`failure_state()` 会报告 `Published`，因为这些内容仍留在文件中。
未写入内容时 abort 同样会结束会话，但没有已发布字节。对应回归测试会检查 `Aborted`、`Published` 和保留的 payload。

### 14.5 Commit error

`LocalFileCommitError` 保留：

- 主 `LocalFileError`；
- `LocalWriteFailureState`；
- 在可安全继续处理时返回 writer 所有权。

调用方可以基于 state 决定重试、清理、保留或人工检查，不能根据 error message 猜测。
Windows Rooted staged writer 若在最终安装前的 identity 复核中发现目标已被替换，失败状态为
`NotPublished`，staging 可供恢复，竞争目标保持原样。native rename 尝试之后的错误则依据实际
观察到的 publication state 分类。

### 14.6 条件写入协议

可选 `digest` feature 增加 `LocalWritePrecondition<T>`、
`LocalFileSystem::open_conditional_writer<D: Digest>()`、
`LocalConditionalWriter<D>` 及有类型的成功/失败结果。`digest` 0.11 是可选依赖；
算法由应用选择，例如 `sha2` 0.11。`Content` 保存完整摘要输出类型，不会截断摘要。
`Absent` 要求仅在目标不存在时发布；后端必须提供原生 no-overwrite 安装能力。
`Content` 必须搭配 `CreateOrReplace`，`Append` 会被拒绝。启用符号链接跟随策略时，
此操作也会被拒绝。

提交顺序如下：

1. 刷新暂存候选 B，并计算摘要。
2. 创建并独立校验 B 的完整副本，作为恢复副本；它与暂存候选具有不同的文件身份。
3. 应用所选元数据策略，并执行请求的文件同步。
4. 在发布前重新检查条件：`Absent` 要求目标不存在；`Content(A)` 重新计算当前目标
   摘要并与 A 比较。
5. 通过平台命名空间协议发布。替换时，核对被移出的旧文件仍符合 A，并核对新目标
   的内容是 B。
6. 若发布后的观测发现冲突，重新检查已安装候选，最多尝试一次回滚，并验证恢复后的
   目标。
7. 发布及必要同步成功后，先删除被移出的旧文件，最后删除 B 的 candidate 副本。清理失败通过
   `LocalConditionalWriteOutcome::cleanup_errors()` 与 `retained_files()` 返回；
   它不会把已经完成的保存改报为失败。

两次旧内容检查是围绕原生命名空间发布的观测，不构成原子 compare-and-swap。其他进程
可能在摘要读取后通过已打开句柄修改旧 inode；ABA 也可能让内容改变后又恢复为同一摘要。
协议会在各检查点核对身份和内容，却不能冻结外部写入者。staging、candidate 副本和
恢复文件名可能出现在父目录中。Rooted 操作保留已打开的目录句柄，并以该句柄作为
命名空间 authority；诊断路径本身不授予访问权限。

`LocalWriteOptions` 分别控制原子性与耐久性。`Required` 要求后端完成所需同步；若命名
空间同步不受支持或同步失败，操作返回 `Err`，并由发布状态和恢复文件说明已经观察到的
结果。`Preferred` 会尝试同步，但可以在 `write_outcome()` 报告 `durable = false` 时
仍然成功。`NotRequired` 不提出该要求。成功 outcome 表示发布和所有必需同步均已完成，
即使后续清理报告了遗留文件也是如此。清理成功路径中，`NotRequired` 会跳过命名空间同步；
`Preferred` 和 `Required` 会尝试同步，同步失败通过 `cleanup_errors()` 报告，不会撤销发布或改写
耐久性结果。失败时用 `reason()`、`stage()`、`publication()`
判断观测结果；若已保留经校验的 B 副本，可通过 `candidate()` 访问。
`LocalRecoveryFile::open_reader()` 会在读取前重新核对恢复文件身份。销毁恢复句柄不会
删除文件。打开中的 writer 调用 `abort()` 或离开作用域会取消发布并尝试删除未发布资源；
commit 错误则把保留的恢复资源移交给错误对象。进程 abort 或机器崩溃可能中断任一步骤，
库不会在重启时扫描孤儿文件。
Windows 上，Host 与 Rooted 使用 `Required` writer durability 打开条件 writer，都会在路径解析
或创建后端资源前返回 `RequirementNotMet`。Linux 和 macOS 可尝试有效配置下的 `Required` 与
`UseStaging`，但仍受文件系统和实际运行操作支持情况约束。恢复文件和条件提交错误满足 `Send + Sync`；条件写入 outcome 也会在
其 digest 类型满足相应约束时满足 `Send + Sync`。这不表示打开中的 writer 可跨线程安全使用。

Windows 会在创建时为条件候选 B 及其独立恢复副本设置受保护的当前用户 DACL。
`Absent` 成功创建新目标时，发布权限可能比父目录继承权限更严格；已有目标的
`PreserveExisting` 仍保留其保护方式。应用需要共享文件时，应在成功发布后显式授权。
此平台行为须用原生 DACL 测试验证，交叉编译不能替代。

当前实现已核实的平台范围：

| 命名空间 | `Absent` | `Content` | 元数据/耐久性说明 |
| --- | --- | --- | --- |
| Linux/macOS Host 和 Rooted | 原生 no-replace 安装 | 支持 | Rooted 使用保留的目录描述符；`Required` 取决于文件及命名空间同步能力。 |
| Windows Host | 原生 no-replace 安装 | 仅 `PreserveExisting` | Content 配合其他元数据策略及 `Required` writer durability 不受支持。 |
| Windows Rooted | 原生 no-replace 安装 | 不支持 | Rooted `Absent` 使用相对已打开句柄的安装；不支持 `Required` writer durability。 |
| FreeBSD 14.3 | 暂不支持 | 暂不支持 | 原生 CI 只检查编译和少量兼容性合同，不再以完整行为套件作为门禁。详见 [FreeBSD 兼容性说明](freebsd-compatibility.zh_CN.md)。 |

Windows Rooted `Content`，以及 Host `Content` 配合 `UseStaging`，在打开 writer 阶段返回
`Unsupported`，早于路径解析、父目录操作或 candidate/staging 创建。Host `Content` 配合
`PreserveExisting` 和有效的 `Absent` 组合保持可用。

Linux 的扩展属性读取会处理长度查询与值读取之间发生的大小变化，包括查询到零长度后、读取前
属性变为非空的情况。若原生读取报告所需空间大于当前缓冲区，读取器会在固定的 8 次尝试预算内重试；
预算耗尽时返回 `ERANGE`。Linux 回归测试通过有序测试检查点覆盖零转非零增长。本证据不代表已验证 Android 运行时行为。

## 15. Lazy directory walk

### 15.1 Walker

`LocalDirectoryWalker` 是惰性迭代器：

```text
Iterator<Item = LocalResult<LocalDirectoryEntry>>
```

它按需读取 directory entry，不预先把整棵树或单个大目录完整收集到 `Vec`。Walker 创建时
固定绑定后的命名空间 root、Options、symlink policy、PWD snapshot 和 authority。

### 15.2 预算

调用方可显式设置：

- `max_depth`；
- `max_entries`；
- `max_seen_name_bytes`；
- `max_open_directories`；
- `deadline`。

未设置时库不添加默认业务上限。设置 `max_open_directories` 后，
`LocalDirectoryReopenPolicy` 决定达到预算时重新打开 frame 还是返回 `ResourceLimit`。

Host 列举即使通过符号链接访问了另一个物理目录，公开 entry path 仍保留请求的 namespace
root，diagnostic path 才可记录实际访问位置。深度限制为零时不会枚举目录子项、返回子项或扣减 entry
预算。当深度、条目数和 seen-name 字节预算均为零时，两种后端都不会枚举子项或扣减 seen-name 预算。
Host walker 在跳过已见名称期间及下一次目录读取前检查 deadline。Rooted 列表也会在路径和符号链接
解析期间（包括每次展开）检查期限，并复用已解析的起始目录。协作式期限不能中断已阻塞的原生操作；
未配置期限时，Rooted 解析不会施加隐藏的符号链接展开上限。
条目预算不计起始目录，而统计通过深度检查的不同具名子项，包括具名检查错误；无法关联具体
名称的目录流错误不计 entry。frame 重开后已处理的名称不重复计数。预算可恰好用满；尝试处理
第 N+1 个符合条件的不同名称时，才会报告 `Entry` ResourceLimit，其返回优先于同一名称的
seen-name 字节超限或具名检查错误。这是错误返回的优先级，不代表原生调用的执行顺序。Rooted
枚举可能先打开子项或查询元数据，再由 walker 应用 entry 预算或跳过重开后遇到的重复名称；该预算
不是元数据查询次数或系统调用次数的严格上限。条目预算为零时不返回子项；在深度允许枚举时，Rooted
仍可能先检查一个子项，再报告预算耗尽。深度限制为零时不枚举子项。
walker 仅在配置 seen-name 字节预算，或有限打开目录预算下 `Reopen` 可能重新访问 frame 时保留
已返回名称。无缓存时，并发目录变化遵循原生 reader 语义，不提供快照或全局 exactly-once 保证；
重开的 frame 仍会抑制先前已返回的名称。
Rooted 和 Host 的 tree copy 都按需推进 directory reader；受限复制允许在仍持有 reader 预算时预读一个子项，不承诺条目排序，也不会
把 native 目录缓冲区误当成应用已处理条目预算。

### 15.3 错误策略

`LocalWalkErrorPolicy::FailFast` 在第一个错误终止，并在返回终止错误前关闭活动 reader、释放其
permit，并释放遍历栈与名称去重缓存。`Continue` 会返回进入子目录时的局部错误，丢弃该分支并继续访问安全的同层条目；全局
条目/名称预算和 deadline 耗尽仍会终止遍历。
不允许向下遍历时，最终链接按自身 metadata 返回，不解析链接目标；例如 Host 非递归遍历会
返回悬空链接条目。递归遍历会尝试跟随符合策略的目录链接，并报告悬空或越界错误。循环通过
目录 identity 检测；输出路径仍保留逻辑链接路径。返回 `None` 或终止错误前，walker 会关闭活动
枚举 reader、释放 reader permit，并释放 frame 与名称去重缓存；Rooted walker 保留共享 root authority。`Continue` 下局部
子目录打开错误只丢弃该分支，并继续访问安全的同层条目，不会终止整个 walker。提前 Drop 未耗尽
的 walker 也会释放其资源，不修改 namespace。

## 16. Copy

### 16.1 统一入口与结果

file 和 directory tree 使用同一个 copy 操作。实现根据 source metadata 和
`LocalCopySourceMode` 选择 file、tree 或返回类型错误。

```text
pub type LocalCopyResult =
    Result<LocalCopyOutcome, LocalCopyFailure>;

pub enum LocalCopyFailureState {
    Unchanged,
    PartiallyPublished,
    Published,
    Indeterminate,
}
```

状态只陈述 destination 的已知事实：

- `Unchanged`：本次操作未改变 destination；
- `PartiallyPublished`：destination 已产生修改，但请求内容未完整发布；
- `Published`：完整内容已发布，随后 metadata/durability/cleanup 步骤失败；
- `Indeterminate`：native failure 无法证明最终状态。

失败状态也包括 `with_create_parent()` 创建父目录产生的命名空间副作用。若本次操作创建了父目录后才失败，
状态为 `PartiallyPublished`，即使目标仍不存在、复制条目统计为零。部分统计不计入这些辅助目录；库不会回滚它们，
以免影响可能已开始使用它们的并发操作。若失败前没有创建父目录或更改目标条目，可以报告 `Unchanged`。
若完整目标已发布后才发生失败，应保留更强的 `Published` 状态；原生结果无法确定目标状态时则报告 `Indeterminate`。

### 16.2 Failure 内容

`LocalCopyFailure` 保留：

- 主 `LocalFileError`；
- request source/target；
- 实际失败 source/target；
- strongest known state；
- partial `LocalCopyStats`；
- 只有清理失败时才存在的 staging path 和 cleanup error。

所有路径遵循虚拟绝对路径契约。

### 16.3 Preflight

在 destructive target I/O 前检查：

- source 与 destination 是同一路径；
- hard-link alias；
- directory destination 位于 source subtree；
- source/destination kind conflict；
- overwrite 与 type-conflict policy；
- required atomicity/durability 是否已知可满足；
- 所有显式 traversal budget 是否有效。

Preflight 只能提前拒绝可证明的不合法情况，不能用不可靠字符串判断替代 authority 操作。

### 16.4 File publication

需要原子 publication 时，staging entry 位于 destination 同目录。Outcome 报告：

- `LocalCopyMethod`；
- `LocalCopyStats`；
- actual atomicity；
- actual durability；
- metadata preservation 结果。

Required semantics 不能通过 outcome 静默降级。Publish 成功而 parent sync 失败时返回
`Published`。

`LocalCopyOptions` 默认不保留源元数据。请求保留 portable permissions 后，文件复制会在
同步与安装前将源权限应用到 staging。发布前失败会保留原目标；如果准备阶段已删除类型冲突目标，
copy failure 会保留该部分变更状态。

Rooted 文件复制使用 `Replace` 替换不兼容的非普通最终目标时，会使用 copy 专用 staging 入口，
保留真实 destination 坐标，只跳过普通 writer 的最终目标类型检查。它会先复制完整替代文件，
再删除原目标；删除前重新核对目标类型和 identity，并保留被并发替换出的新条目。删除前的复制与
预算失败会保留原目标及字节。typed remove 之后，no-replace 安装仍可能以 `PartiallyPublished`
失败。这不提供目录替换事务或完整回滚；identity 核查与删除仍是两次原生操作。

### 16.5 Tree copy

Tree copy 按 Options 控制递归、symlink、metadata 和预算。特殊文件默认拒绝，除非公开策略
明确允许。发生错误时保留已经创建的 entry 统计并报告 `PartiallyPublished`；本库不假装
能够普遍事务化整棵目录树。

目录树复制会在副作用前拒绝相同或互为祖先的源和目标目录，包括通过现有前缀解析得到的祖先目标；
若要替换整棵树，应复制到无祖先重叠的兄弟暂存路径，再按应用策略发布。Copy 永远不得修改 source。

Host 与 Rooted 的复制统计含义一致：`files` 计入复制的普通文件和链接，`directories`
只计入新建目录，`bytes` 只计入普通文件字节。`overwritten` 包括被替换的条目，以及
`Overwrite` 策略下合并的已有目录，包括复制根目录。`Skip` 仍会合并同类型目录，
但不把这些合并计为覆盖。

若一次成功的复制跳过了所有条目，则不会发布目标，也不会执行发布后的命名空间同步；结果为 `atomic = false`、
`durable = false`、`metadata_preservation = None`。但显式请求 `Permissions` 时，目录合并仍可能应用遍历目录权限；
这类副作用独立于内容计数报告。实际复制的零字节文件仍计入 `files` 并走正常发布流程。
失败时即使统计为零，也不能据此推断目标未变或全部跳过。

目录树复制准备阶段可能先删除类型冲突的目标，再安装替代条目。后续步骤失败时，即使已复制文件统计
仍为零，只要该删除已经改变目标，就会报告 `PartiallyPublished`。目标状态应合并已发生的发布事实，
不能只根据错误阶段推断。

仅当 writer 所在后端支持所需的父目录同步协议且发布实际到达安装后的祖先同步阶段时，
才会在创建缺失父目录并要求 Required durability 的情况下逐一同步新建祖先。该阶段失败仍表示
目标已经发布，返回 `Published` 与不完整发布错误；调用方必须检查类型化状态，目标字节仍可观察。

### 复制源模式

| 模式 | 普通文件 | 最终链接，包括悬空链接 | 实体目录 | 特殊文件 |
| --- | --- | --- | --- | --- |
| `Entry` | 复制内容 | 复制链接本身 | `RequirementNotMet` | `Unsupported` |
| `Tree` | `RequirementNotMet` | `RequirementNotMet` | 复制目录树 | `Unsupported` |
| `Auto` | 按条目复制 | 按条目复制 | 按目录树复制 | `Unsupported` |

`with_entry_source()` 选择单个普通文件或链接条目，`with_tree_source()` 要求源为实体目录。
`with_source_mode(LocalCopySourceMode::Auto)` 会明确恢复自动判断。源类型拒绝发生在创建
目标父目录或修改目标之前。目录限定路径语法单独校验，可能在分派前返回 `NotDirectory`。
源模式判断不跟随最终链接；递归目录树内部遇到的目录链接仍按有效遍历策略处理。
源模式不会改变中间链接解析或目录树的链接遍历语义。

目录树复制无法提供强制原子性或持久性，链接复制无法提供强制原子性。请求无法满足的
`Required` 保证时，会在修改目标前返回 `RequirementNotMet`。链接持久性要求平台支持，
并同步目标父目录和新建祖先目录。Windows 链接类型必须从不跟随源链接的
metadata 读取；删除已有目录链接时必须使用原生目录链接删除操作，并保留其指向的内容。

Host 目录复制预检使用 `canonicalize_existing_prefix` 判断重叠，因此可能跟随已有的最终目标链接。
例如，`container/source` 与 `alias -> container` 并存时，目标 `alias` 的 referent 是源的祖先，
复制会在修改前以 `InvalidPath`/`Unchanged` 拒绝。这项保守预检不改变发布规则：替换最终链接时仍替换链接条目，
不会通过链接写入 referent。Rooted 预检仍受其自身 authority 限定。

## 17. Directory create、delete 与 rename

### 17.1 Create directory

`LocalCreateDirectoryOptions` 控制 recursive 与 exists-ok：

- 非递归模式要求 parent 已存在；
- 递归模式只创建缺失目录，不替换非目录 entry；
- exists-ok 只把“目标已经是目录”视为成功；同名其他类型仍返回 type conflict；
- outcome 明确报告本次是否创建了目标目录。

Rooted `/` 已存在；exists-ok 为 true 时返回 `created = false`，否则返回 AlreadyExists。

Recursive create 不是事务。若已经创建至少一个父目录后失败，返回
`LocalFileErrorKind::PublicationIncomplete`，`path` 指向第一个未能完成的虚拟绝对路径；
已经创建的目录不回滚。尚未创建任何 entry 时保留原始错误 kind。

### 17.2 Delete

file 和 directory delete 分开，避免调用方意外删除错误类型：

- `delete_file` 删除 regular/symlink/非目录 entry，不跟随最终链接；
- `delete_directory` 只删除目录；recursive 必须显式设置；
- missing-ok 只改变 NotFound 结果，不吞掉 permission、type 或 I/O 错误；
- Rooted `/` 永远不能删除。

严格和递归目录删除都会在原生调用之间检查协作式 deadline；即使严格删除空目录，零 deadline 也会在
移除前超时。文件删除只处理一个非目录条目或链接，不使用目录 deadline。递归删除还可限制深度、已发现
条目数和待处理路径字节数。请求目录计为一个条目、深度为零；发现子项后先扣减预算再入队。待处理路径
预算统计队列内路径的原生编码字节，不包括分配器开销和枚举中的临时对象。默认均为 `None`，原生默认值
可由显式 Options 替换，强制上限由 provider 适配层保证。

Recursive delete 不是事务。预算失败即使发生在部分删除之后，也保留类型化资源事实。若至少一个 entry 已删除后失败，返回
`LocalFileErrorKind::PublicationIncomplete`，`path` 指向失败的虚拟绝对 entry；已经完成的
删除不回滚。尚未删除任何 entry 时保留原始错误 kind。`LocalDeleteOutcome` 只表示完整成功，
调用方处理 `PublicationIncomplete` 时必须重新检查剩余树，不能根据 message 猜测状态。

Host 与 Rooted 的操作/类型契约保持一致：`delete_file` 遇到实体目录返回 `IsDirectory`，
遇到最终符号链接（包括指向目录的链接）只删除链接自身；`delete_directory` 在递归和非递归
模式下遇到普通文件或最终符号链接均返回 `NotDirectory`，且不删除该 entry。
`missing_ok` 只把请求根本身不存在转换为 `deleted = false`；递归中的子项缺失及其他遍历
失败仍返回错误。Rooted `/` 继续禁止删除。这些检查是不跟随链接的观察，不能宣称能抵抗
不受信任并发改名者的原子替换。

### 17.3 Rename

```text
pub type LocalRenameResult =
    Result<LocalRenameOutcome, LocalRenameFailure>;

pub enum LocalRenameFailureState {
    Unchanged,
    Renamed,
    Indeterminate,
}
```

Rename 必须使用同一 authority 内的 native rename primitive，永远不在本库内伪装成
copy+delete。跨 device 或无法满足 no-replace/replace guarantee 时返回明确错误。

`LocalRenameOptions` 表达 overwrite 和 durability。Rename 的 namespace transition 本身必须
原子；它不是一个可以通过 Options 静默降级的偏好。

Native rename 成功但 parent durability 失败时，failure state 为 `Renamed`。只有能证明
source/target 未改变时才返回 `Unchanged`；不确定的 native error 返回 `Indeterminate`。

source 或 destination 为 Rooted `/` 时返回 `InvalidPath`。

## 18. Temporary resource

### 18.1 所有权与发布分别表达

`LocalTempFile` 和 `LocalTempDirectory` 通过 `outcome::LocalTempSourceState` 表达
清理责任。两个资源的 `source_state()` 返回实时资格：

| 源状态 | 含义与允许操作 |
| --- | --- |
| `Owned` | 仍有操作原临时实体的资格；每次破坏性操作前仍须复核身份。部分清理可能已改变内容。 |
| `CleanupRequired` | 原实体已离开源位置，只剩独立的每资源 sandbox 目录结构需要清理；这本身不保证访问控制。禁止 persist 和 keep。 |
| `Released` | 无剩余清理责任；cleanup 幂等成功，persist 和 keep 被拒绝。 |
| `Indeterminate` | 无法证明源命名空间操作资格；persist、keep、显式 cleanup 与 Drop 删除均被禁止。 |

默认 Host 临时文件或目录创建若在 sandbox/子项创建后失败，会一直保留原生清理 owner，直到清理成功或将责任交给错误对象。
若清理也失败，返回的 `LocalFileError` 同时携带 `cleanup_error()` 和 `temp_recovery()`，调用方解决清理条件后可通过 owner 重试。
身份未知时不得仅凭路径删除。
Rooted 默认创建遵循相同的结构化恢复合同，并使用保留的 root/parent authority；诊断 Host 路径不授予清理权限。

`outcome::LocalPersistFailureState` 是另一个独立事实轴：本次目标发布状态为
`NotPublished`、`Published` 或 `Indeterminate`，不能单独推断源资格。构造错误时必须明确
传入源状态，不得用 stage 或 `io::ErrorKind` 重建所有权结论。

### 18.2 创建位置与路径

parent 可以是命名空间绝对或相对路径；未指定时使用创建操作捕获的 filesystem PWD。
相对 parent 保存创建时 PWD 快照，绝对 Host parent 不额外查询 PWD。资源保存创建 authority、
链接策略和命名空间绝对路径，之后修改 filesystem 配置或 PWD 不会改变它们。
prefix、suffix 会先组合成完整名称再校验。分隔符、NUL、控制字符、Windows 禁用标点、末尾
空格或句点，以及 `CON.txt` 这类设备保留名称都会被拒绝；校验先于父目录创建和条目 I/O。
`max_attempts` 为 `None` 时名称冲突尝试不限；`Some(0)` 无效，创建入口会在产生副作用前返回
`InvalidOptions`。正数包含首次尝试，只有名称冲突会重试，其他原生错误立即返回。

`LocalTempFile::creation_parent()` 与 `LocalTempDirectory::creation_parent()` 返回创建时捕获的
绝对父目录坐标。Host 返回 backend 实际使用的父目录，可能已解析输入别名；Rooted 返回虚拟根下
的绝对路径，不暴露 diagnostic root。该快照在 close 和 cleanup 后仍可查询。适配器可相对该坐标
计算资源路径后缀，再拼到调用方请求的 parent 上，以保留请求别名；无需依赖 sandbox 名称或层级。

`LocalDirectoryHandle::create_staged_directory()` 始终在已打开的固定 authority 下创建。
其中 `LocalTempDirectoryOptions` 的 prefix、suffix 和可选 `max_attempts` 会控制名称和重试预算；
`parent`、`create_parent` 字段不为这个入口选择其他父目录。无界的冲突预算不会隐含收紧为固定
次数。整树验证、权限转换和文件同步把 `max_depth` 视为包含边界的完整性上限：恰好位于上限的
条目有效，超过上限返回 `ResourceLimit`，空树在深度零时有效。展示 walker 仍保留自己的截断语义。

### 18.3 独立的每资源 sandbox

资源先在选定 parent 下创建独立的每资源 sandbox 目录结构，再创建实际实体；这描述目录结构，
不构成跨平台访问控制保证。Unix 创建 helper 会请求 `0700` mode，Windows 的 `PlatformDefault`
会继承父目录 ACL。需要隐私保证的调用方应显式请求 `LocalPrivacyRequirement::Required` 并处理失败；
该保证会在创建期间检查。`path()` 包含生成的 sandbox 组件。cleanup 先删除实体，再移除空 sandbox。
persist 与 keep 将实体发布到 sandbox 外。
发布成功后的 sandbox 清理失败，由 `LocalPersistOutcome::cleanup_state()` 和
`cleanup_error()` 报告，不改成可重试发布的错误。sandbox 缩小普通替换的暴露面，
但不构成抵御任意并发写入者的绝对同步边界。

### 18.4 Close、keep 与 cleanup

`LocalTempFile::close(&mut self)` 只关闭内容句柄，不改变源资格，也不解除清理责任。
仍为 Owned 的已关闭文件可以 persist、keep 或 cleanup。`keep(self)` 使用与 persist 相同的
资格与发布协议，只是目标由库生成，位于 sandbox 外的 sibling 路径，返回 `LocalPersistOutcome`。
文件同步前会比较当前打开句柄与保留的源 identity；通过 `as_file_mut()` 换入其他文件句柄，
不能让同步误作用于另一个文件。关闭后重新打开的句柄也会在同步前再次核对 identity。
Windows 私有句柄的原生同步 I/O 契约尚未在 Windows runner 上验证，此行为仍待原生平台验证。

`cleanup(&mut self)` 显式报告失败。源实体删除后进入 `CleanupRequired`，剩余 sandbox
删除后进入 `Released`。部分目录删除失败且源树仍归 guard 所有时保持 `Owned`，同时保留
准确副作用与失败路径。Drop 只对仍能证明的责任尽力清理，静默失败，绝不删除 Indeterminate
源。丢弃错误也会丢弃它保留的资源，仍受同样约束。
Unix 身份检查会以非阻塞方式打开被替换的条目，因此 FIFO 不会令检查等待；身份不匹配的 FIFO 会保留。
Linux 子进程证据覆盖显式 cleanup 和 Drop，但不消除检查与 unlink 之间的独立竞态，也不证明 Windows 原生行为。

### 18.5 Persist 与恢复

`persist(target)` 和 `persist_with(target, options)` 消耗 guard，要求命名空间绝对目标。
两个资源均提供
`persist_at(self, base: &Path, target: &Path, options: LocalPersistOptions)`，错误同样保留资源。
base 必须是现存绝对目录，不含字面 `.`/`..`，按创建时链接策略解析；target 必须非空且相对，
不能带 root 或原生 prefix。target 的 parent component 按 Host 原生或 Rooted 词法规则处理。
base 不是新 sandbox，Rooted `/` 不得成为目标。创建 PWD 只用于诊断，不为之后的发布提供基准。

先验证生命周期资格，再解析新目标。资源仍有资格时，无效参数在源同步/关闭与创建父目录前
返回 `ResolveTarget`；已无资格的资源则直接拒绝，保留原状态，错误参数不能恢复 Owned。
发布使用创建 authority 下的 native rename/install，不提供跨文件系统复制或目标回滚。
outcome 报告命名空间绝对目标、方法、实际原子性/耐久性及 sandbox 清理详情。
要求文件耐久性时，发布前同步内容，发布后同步父目录链；目录 guard 无法证明任意后代已同步，
Required 会在发布前失败，Preferred 也不会报告完整目录耐久性。

| 场景 | 本次发布状态 | 源快照 | 恢复方式 |
| --- | --- | --- | --- |
| Owned 资源的目标验证或父目录准备失败 | `NotPublished` | `Owned` | 修正目标，重试、keep 或 cleanup。 |
| no-replace 冲突，源身份有效 | `NotPublished` | `Owned` | 换目标或明确改变策略后重试，或清理。 |
| 发布前源身份不匹配 | `NotPublished` | `Indeterminate` | 只读诊断，不能删除替换条目。 |
| 无法证明 native install 是否生效 | `Indeterminate` | `Indeterminate` | 不得自动探测后恢复资格或删除。 |
| 安装成功，随后同步失败 | `Published` | `CleanupRequired` | 保留目标，只清理 sandbox，禁止重发或回滚。 |
| 对 CleanupRequired / Released / Indeterminate 再次发布 | `NotPublished` | 原源状态 | 拒绝本次发布，保留限制及先前发布历史。 |

`LocalPersistError::state()` 与 `source_state()` 都是构造错误时的快照。通过 `resource_mut()`
操作后，要从 `resource().source_state()` 读取当前资格。`into_parts()` 返回
`error::LocalPersistErrorParts<T>`，包含公开具名字段：

```text
error: LocalFileError
resource: T
requested_target: PathBuf
resolved_target: Option<PathBuf>
stage: LocalPersistStage
state: LocalPersistFailureState
source_state: LocalTempSourceState
```

`requested_target` 保留请求拼写；只有目标绑定已经确立命名空间路径时，`resolved_target`
才有值。状态字段不会随资源操作更新。后续被拒绝的调用只说明本次 NotPublished，
不表示先前已发布目标消失。可运行恢复示例见[用户指南](user_guide.zh_CN.md#临时资源发布与失败恢复)。

### 18.6 临时目录后代路径

`child(component)` 只接受一个合法正常名称。`descendant(path)` 只接受非空、全部由正常
名称组成的相对路径，拒绝绝对路径、原生 prefix/盘符、字面 `.`、`..` 和 NUL。
`a/b` 成功；`a/../b`、字面 `a/./b` 和空路径失败，即使词法折叠后仍位于临时目录内也拒绝。
`Path::components()` 可能隐藏内部字面 `.`，因此须保留现有显式点段检查。这与
`LocalRelativePath` 的严格组件契约一致，不新增另一套归一化器。普通 Rooted 操作仍允许
未越根的词法 parent；普通 Host 路径仍保留原生解析顺序。

这些助手只返回命名空间绝对路径，不打开或创建条目。返回的 `PathBuf` 不赋予 Rooted 权限，
也不证明磁盘上 symlink 目标安全。[临时目录公开契约测试](../tests/temp/local_temp_directory_tests.rs)
及可运行的[清理示例](user_guide.zh_CN.md#临时目录清理限制) 应锁定上述接受和拒绝集合。

### 18.7 身份与权限边界

backend 独占创建时的原生 identity，每次破坏性操作前复核。身份不匹配后源永久进入
Indeterminate，后续可写句柄访问不得绕过该状态。Rooted 资源始终使用保留的打开根句柄，
不得按诊断路径重新打开；Host 使用创建时绑定的原生路径和身份。源根失踪或被替换必须按
身份规则区分，不能把所有 NotFound 当作删除成功。

身份检查与之后的原生操作仍可能被并发替换穿插，文件系统也可能复用身份。
本契约不消除所有 Host 命名空间 TOCTOU，不扩大链接跟随权限。需要更强清理保证时，
调用方应使用可信 parent 或自行同步。

### 18.8 目录清理限制与计费

`options::LocalTempCleanupLimits` 保存可选 `max_depth`、`max_entries`、
`max_pending_path_bytes`、`deadline: Duration`，`new()` 与 `Default` 全部无界。
每项有 getter、`with_*`、`without_*`，不提供 recursive 或 missing-ok 开关。
`LocalTempDirectoryOptions` 通过 `with_cleanup_limits` 保存、`cleanup_limits()` 读取；
`LocalTempDirectory::cleanup_limits()` 读取已存值，`set_cleanup_limits()` 不执行 I/O，
`cleanup(&mut self)` 保持原签名。

显式 cleanup 和 Drop 使用同一组已存限制。每次调用开启新预算；显式失败后 Drop 最多
最后尝试一次，绝不退回无界清理。deadline 是每次调用的协作式时长，不是对象生命期额度，
也不是中断原生 I/O 的硬实时保证。零值与非法组合沿用 LocalDeleteOptions 校验，并在任何
删除前完成。需要更大重试额度时，调用方必须明确调高限制。

根深度为 0、计为一个条目。后代入队前扣减条目额度；待处理路径只统计工作队列保留的
原生编码路径字节，不计分配器开销、reader 缓冲和当前枚举对象。
sandbox 释放最多额外执行一次原生删除，不计入源树条目/路径预算。deadline 从 cleanup
入口开始，贯穿树删除；移除 sandbox 前检查同一个 deadline，不重启计时。

`LocalStagedDirectory` 会把创建时的 cleanup limits 交给 owner。除非调用方显式调用
`set_cleanup_limits()` 替换限制，否则显式 cleanup 和最后一次 Drop 尝试都使用创建预算；Drop
不会退回无界清理。

临时清理复用递归删除的无排序后序调度器，子链接只删自身，不跟随目标。不保证删除顺序
或常量内存。部分删除失败保留精确副作用，原源树仍归 guard 所有时为 Owned；若再发布，
发布的是剩余内容。源实体删除后 sandbox 失败为 CleanupRequired，重试只清理 sandbox。
并发新增条目导致 DirectoryNotEmpty 时返回错误，不无限重扫。枚举、原生 I/O 与预算失败
均保留原始原因和准确失败路径。

### 18.9 Stage 恢复与 seal

`open_staged_directory()` 会在保留的 parent authority 下重新解析 stage 名称，并先核对期望 identity。
它创建的 cleanup owner 在所有启用的验证规则完成前保持未 armed；即使未提供 exact entry set，
独立的链接、特殊文件、外部硬链接与资源预算规则也会执行。验证失败或 unwind 只释放句柄，
不会删除恢复目录。全部验证通过后才接管后续清理责任；成功后的显式 cleanup 和 Drop 遵循普通
owner 契约。默认选项保留 verifier 无需递归时的快速路径。

`LocalTempFile::seal_with_options()` 会消费可写 owner。成功返回 `LocalSealedTempFile`，它是
只读清理 owner；失败返回 `LocalTempSealError`，其中仍持有资源。调用方先读取 `cause()` 与
access state 快照，再通过 `into_resource()` 取回 owner。`Writable` 可让应用考虑有限重试，
`ReadOnly` 和 `Indeterminate` 不应触发再次写入。这个状态不是权限回滚证明：此前的权限修改可能已生效。
调用 `into_resource()` 后，临时资源由调用方持有。cleanup 失败时，调用方必须同时保留该资源和
`LocalFileError`；普通清理错误不会重新接管已经取出的 owner。显式重试可参考指南中的
`PendingSealCleanup`。seal 尝试后原 writer owner 已被消费，不能继续使用。

## 19. 结构化错误

### 19.1 基础错误域

```text
pub type LocalResult<T> = Result<T, LocalFileError>;

pub struct LocalFileError {
    kind: LocalFileErrorKind,
    operation: LocalFileOperation,
    path: Option<PathBuf>,
    target: Option<PathBuf>,
    current_directory: Option<PathBuf>,
    reason: Option<&'static str>,
    source: Option<LocalFileErrorSource>,
    cleanup_error: Option<Box<LocalFileError>>,
}
```

字段是概念模型；实现可以用等价的紧凑表示。必须可稳定查询 kind、operation、主路径、目标
路径、PWD context、typed source 和 cleanup error。

`LocalFileEffectState` 是基础错误的增量兼容词汇。`cause_kind()` 查询目前可知的底层原因；
`effect_state()` 对 `PublicationIncomplete` 报告 `PartiallyApplied`，对 `Indeterminate`
报告 `Indeterminate`。普通错误的 `effect_state()` 返回 `None`，表示基础错误没有足够的
副作用证据，不表示 `Unchanged`。`Unchanged`、`Applied` 及精确恢复状态仍由 copy、rename、
writer 和 persist 的专用 failure 类型负责。

### 19.2 Path context

路径规范化失败时：

- `path`/`target` 保留调用方输入；
- `current_directory` 保留解析 snapshot；
- kind 为 `InvalidPath`；
- reason 明确指出 root escape、prefix、NUL 或其他路径契约。

规范化成功后的 I/O/operation error 使用虚拟绝对 path/target。Host physical diagnostic path
不覆盖主路径字段，可作为受控诊断附加信息。

例如：

```text
kind: InvalidPath
operation: OpenReader
path: "../../../../etc/passwd"
current_directory: "/work/project"
reason: "path escapes the virtual root"
```

Conditional writer 错误在可用时保留创建时的 PWD context。commit、abort 和 cleanup 诊断使用
该快照，不再查询之后变化的进程 PWD；Rooted namespace path 不会被当作物理 Host 路径公开。
读取 helper 即使在打开 reader 阶段失败，也保留公开的 `Read` operation；完整读取的结构化错误还会保留
解析后的命名空间路径和本次请求捕获的 PWD。

读取字节上限错误通过 `LocalFileError::read_limit_error()` 查询，其中的
`LocalReadLimitError { limit, observed }` 保留上限和证据。`observed` 是预检时看到的 metadata
长度，或读取证明的下界（增长哨兵处为上限加一），不代表文件最终长度。分配失败仍分类为
`ResourceLimit`，并保留原生分配错误及稳定原因；容量运算溢出使用独立原因，不伪报为输入超限。

### 19.3 Error kind

`LocalFileErrorKind` 至少区分：

- `InvalidPath`；
- `InvalidOptions`；
- `InvalidState`；
- `NotFound` / `AlreadyExists`；
- `NotDirectory` / `IsDirectory` / `TypeConflict`；
- `PermissionDenied`；
- `Unsupported`；
- `RequirementNotMet`；
- `ResourceLimit`；
- `DataCorruption`；
- `PublicationIncomplete`；
- `Indeterminate`；
- ordinary `Io`。

`ResourceLimit` 只能来自调用方显式预算或操作系统实际限制，不能来自隐藏实例 cap。

### 19.4 Operation

`LocalFileOperation` 表达失败发生的公共语义，包括 configure、set-current-directory、path
compose、metadata、open/read/write、list、copy、create/delete、rename、temp、persist、
commit、abort 和 cleanup。外层操作错误保持外层 operation；底层 stage 通过 typed source 或
专用 failure 表达，避免调用方看到无关内部函数名。

### 19.5 Typed source

`LocalFileErrorSource` 至少保留：

- `std::io::Error`；
- `LocalPathCodecError`；
- 结构化 resource-limit detail。

转换成 `io::Error` 是显式的 lossy adapter 操作；默认错误链不得丢失 publication state、
path codec kind 或 cleanup error。

### 19.6 专用 failure

以下结果继续使用专用类型：

- `LocalCopyFailure`；
- `LocalRenameFailure`；
- `LocalFileCommitError`；
- `LocalPersistError`。

专用 state 是恢复逻辑的一部分。Display message 只用于人类诊断，不能成为下游分支依据。

## 20. Capabilities、requirements 与运行时事实

### 20.1 Capability snapshot

`LocalFileSystemCapabilities` 报告当前 build/target 是否实现完整协议：

- rooted operations；
- atomic rename；
- atomic replace；
- 可以尝试 atomic no-replace temp persist；
- durable rename；
- durable file copy。
- durable writer publication。
- durable temporary-file persistence。

临时资源持久化的查询方法是 `can_attempt_atomic_temp_persist()`。它只表示当前 build/target
实现了原子尝试协议，不承诺任意 source/target 都能原子完成；是否位于同一 filesystem、
namespace policy、mount 行为和运行时竞争仍会决定每次调用的实际 outcome。已弃用的
`supports_atomic_temp_persist()` 仅用于源码兼容，语义完全相同，不提供更强保证。

这些 flag 描述库实现能力，不代表任意 runtime mount、network filesystem 或硬件一定支持。
调用方必须同时检查 capability snapshot 和实际操作返回的 typed outcome。
路径限制的每个数值必须结合 `LocalPathLengthUnit` 解释：Unix 为 `Bytes`，Windows 为
`Utf16CodeUnits`；无法证明的整路径上限保持 `Unknown`，不得将 UTF-16 限制换算为 UTF-8 byte。

### 20.2 Requirement

```text
pub enum LocalAtomicityRequirement {
    Required,
    Preferred,
    NotRequired,
}

pub enum LocalDurabilityRequirement {
    Required,
    Preferred,
    NotRequired,
}
```

- `Required`：不能满足时返回 `RequirementNotMet`，并尽可能保证 namespace 未改变；
- `Preferred`：允许安全降级，但 outcome 必须报告实际结果；
- `NotRequired`：调用方不要求该保证，仍可使用平台自然提供的能力。

Capability preflight 和 operation outcome 都不可省略：前者帮助规划，后者陈述实际执行结果。

### 20.3 Runtime probing

`limits_at()` 和 `space_at()` 从规范化路径的 nearest existing authority handle 探测，避免为
不存在 target 错误地要求最终 entry 已存在。探测失败返回结构化 error，不伪造值。

## 21. Clone、并发与线程边界

### 21.1 Clone

`LocalFileSystem::clone()`：

- 共享 immutable authority core；
- Rooted 复制虚拟 PWD；Host clone 继续观察进程全局 PWD；
- 复制 symlink policy；
- 复制全部默认 Options。

Clone 后修改 Rooted 实例的虚拟 PWD 或任一实例的默认 Options 不影响另一个实例。Host
setter 修改进程全局 PWD，因此所有 Host clones 都可观察。Rooted clones 仍指向同一个打开的
根 authority。

### 21.2 配置与操作

- 配置 setter 使用 `&mut self`；
- filesystem 操作使用 `&self`；
- 不使用 `Mutex`、`RwLock` 或对配置的内部可变性；
- 不提供多个线程并发修改同一实例的内部同步。

调用方通常为每个线程持有自己的 clone。必须共享可变实例时，由调用方使用
`Arc<Mutex<LocalFileSystem>>` 或其他同步边界。

库不通过人为 marker 强制取消 `Send`/`Sync`；auto trait 由实际字段决定，但“配置可并发
修改”不属于 contract。

### 21.3 已打开资源

Reader、Writer、Walker 和 temp resource 不借用可变 filesystem 状态。它们拥有或共享所需
handle、规范化路径、Options 和 PWD snapshot，因此可以在 filesystem 修改配置或销毁后继续
遵循创建时契约。

### 21.4 与运行时无关的异步 facade

可选 `async` feature 提供 `AsyncLocalFileSystem` 和 operation handle。它通过有界
`LocalIoExecutor` worker 组执行阻塞的本地文件操作，不是内核原生异步文件 I/O，也不选择
应用使用的运行时。Host 路径绑定到 facade 捕获的基准目录；Rooted 操作继续使用已打开的
authority。已接纳请求持有自己的输入和提交时 options，之后修改 facade 配置不会改写排队任务。

`LocalExecutionConfig` 为 worker、队列、waiter、自有字节、原生句柄、临时磁盘和事实记录
设置上限。`LocalOperationOptions` 可收紧适用操作的字节和句柄额度。其 `max_disk_bytes` 仅用于
staged tree 发布；读取和 metadata 观测不使用该单操作磁盘上限。对 staged tree，该额度必须大于零、
不超过 executor 总额度，并足以容纳完整 staged payload。额度无效或不足时，提交会连同原 request
一起拒绝。额度有效的操作仍会竞争 executor 磁盘共享池中当时可用的容量；单操作额度本身不预留共享资源。
提交前获取 queue/waiter permit，任务开始或被拒绝时
释放。operation result 与 settlement 是两个阶段：等待最终释放前，调用方须关闭或转交返回资源
及清理 owner。取消或停止操作不代表已经开始的原生调用会被中断；清理尚未确认时，恢复 owner
仍可继续提供核查与重试入口。

`request_stop()` 请求协作式取消；其返回值只表示请求是否被接受。`submit_read_all` 会在读取块之间
检查停止请求；`submit_read_all_with_observer` 不会增加这些逐块停止检查。其他操作则在各自定义的检查点处理。
已经开始的原生调用不会被中断。放弃等待 outcome 的 future
只会结束这次等待，不会替调用方请求停止，也不会取消已接纳任务。需要停止时应显式调用
`request_stop()`，随后取得 outcome；关闭或转交结果中返回的资源后，再等待 settlement。

完整读取会独立返回 `LocalFactObserver` 和字节结果。`submit_read_all` 在每个读取块之间
检查协作停止请求，并通过同一个 reader 在读取前后观察变化；这无法保证原子快照。
`submit_read_all_with_observer` 保留普通完整读取的执行方式，不增加逐块停止检查。两种路径都通过
operation outcome 交付字节。`LocalReadAllOptions::with_max_bytes` 设置显式内容上限；executor 和
单操作的 `max_owned_bytes` 以及共享字节池分别限制自有内存，已接纳的并发读取会竞争该池。显式内容
上限与内存上限相等时，优先报告读取上限诊断；其他内存额度失败会标明资源为 `OwnedBytes`。调用方
应分别检查 outcome 与 observer，释放操作持有的资源后再等待 settlement。

异步目录 walker 持有原生 iterator、一份有界批次字节 reservation、一份用于活跃枚举 reader 的
executor 普通句柄池 reservation 和一份 cleanup reservation。reader reservation 按有效
`max_open_directories` 上限原子申请整份：缺省为一，显式正数则按该数值预留。零仍是无效 walker
选项；请求超过 executor 总容量或共享池无法满足完整预留时，以 `CapacityExceeded` 拒绝。相同有效
上限会传给原生 walker。关闭确认后整份预留归还，即使实际活跃 reader 少于预留数。临时路径解析句柄、
捕获的根 authority 与 cleanup 容量仍分别核算。每个
`next_batch()` 请求都有稳定标识：取消这次等待不会取消已接纳的 worker 请求；若批次先收集到成功路径，再遇到
iterator 错误，会先返回成功前缀，再交付后发错误。显式关闭、自然 EOF 和丢弃未完成 walker 共用同一停止流程。
停止时丢弃缓冲条目、延迟错误及尚未交付的 worker 结果；迟到完成不能重新发布这些结果。成功清理会先销毁
iterator，归还 handle、批次字节和 cleanup reservation，再发布终态关闭结果。`close()` 和 observer 的所有
活跃等待方共享该结果；通知在状态锁外逐一执行。清理任务被拒绝或 panic 时，关闭保持未确认，保留原生 owner
及其字节 reservation，并向每个等待方返回相同错误。关闭确认后，即使发布结果的 worker 回调尚在返回，批次字节
reservation 也已可复用。已经返回的路径批次仍由调用方持有，公开类型继续是 `Vec<PathBuf>`。

提交 walker 时会先从共享池预留完整的 reader 上限。资源充足时，零上限才会进入任务并由 operation
outcome 报告 `InvalidOptions`；无法预留完整额度时，会先以 `CapacityExceeded` 拒绝提交。worker 最多保留
一个 256 KiB 批次，以及一条最多 256 KiB 的延迟前瞻路径。单条路径超过前瞻上限时会被丢弃并报告资源
限制错误。这两份额度分别计算，路径字节保留量最多 512 KiB，不包括分配器开销。

walker 发布前会先预留 cleanup reservation，因此普通队列暂时已满不会占用它的清理槽位。executor
关闭则不同：worker queue 会永久拒绝清理，settlement 会通过 recovery handle 保留 owner。重试该
handle 不能重启已停止的 executor；调用方须保留 owner 交给运维处理。内部 panic 注入验证了保留
owner 的路径，但不能证明用户可触发暂态清理拒绝。

`AsyncLocalFileWriter` 保留同步 writer 的 staged/append 区别。Staged 字节在 commit 前不会
发布；append 字节在 worker 确认每次写入时即已发布。Commit 先等待已接纳字节完成，再入队一个
稳定 worker 请求。第一次 poll 会先建立屏障，再开始排空；从这时起新的 write 和 flush 会被拒绝。
排空成功后才会入队 native commit。取消 future 只取消这次等待；再次调用 `commit()` 会继续排空，
或观察原先入队请求的结果。可重试提交失败会重新开放 writer；成功和不可重试失败均为终态。
Staged writer 只有在 commit 尚未开始时关闭才会被放弃。Staged 的 settle 失败依据 worker 确认事实
映射发布状态；无法提供事实的自定义 driver 必须报告 `Indeterminate`。Append observer 即使遇到
后续写入失败，也保留已确认的字节数和发布事实；空 append commit 不增加发布或修改事件。

即使等待提交超时，`close()` 仍会完成所有已开始的提交（因此可能发布内容），再关闭剩余 owner，包括仍在排空且尚未入队的提交。若提交结果
尚未返回，`close()` 会保留该类型化结果供下一次 `commit()` 取回。commit 开始前关闭 staged writer
会调用 native abort 并报告清理错误；worker 保留 native owner，使托管清理或 recovery 可以重试。
Append close 保留已经发布的字节。close 缓存的提交结果只交付一次；其中的错误因 writer 已进入终态而
不可重试，而在关闭前观察到的同一可重试失败仍允许重试。只有类型化错误可重试且 `commit_error().state()` 为
`NotPublished` 时才重试。`Published` 表示发布已确认，`Indeterminate` 需要核对；两者都不能授权
重放整批写入。提交和关闭诊断必须分别保留，包括两者都失败时。写入错误也必须走关闭路径；若关闭
失败，应同时报告两项错误。

首次 poll `close()` 时 writer 进入 closing 状态。此后非空 write、flush 和未开始的 commit
都会立即失败；丢弃 close future 不会重新开放 writer，再次 poll `close()` 会继续同一关闭流程。
仅创建但从未 poll 的 future 没有副作用，零长度写入维持原有行为。查找结构化 `LocalFileError` 时，先通过每一层 `io::Error` 的 `get_ref()` 检查直接载荷，再跟随
`Error::source()`。`io::Error` 可能直接返回载荷的来源；若只遍历 `source()`，就会跳过载荷本身，
因此嵌套的每层 `io::Error` 都要检查。原始关闭错误仍可用于诊断；重复调用 `close()` 会保留同一
结构化清理错误，包括可通过 `operation()` 识别的 `Abort` 错误；诊断时保留原始 `io::Error`。
写入和关闭同时失败时，关闭错误仍为主原因，写入错误作为
附加诊断上下文保留。

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
struct Diagnostics {
    write: Option<qubit_io::TransferError>,
    commit: Option<Result<qubit_local_files::outcome::LocalWriteOutcome, qubit_local_files::operation::stream::LocalStreamCommitError>>,
    close: Option<std::io::Error>,
}

# #[cfg(feature = "async")]
# async fn publish(
#     writer: &mut qubit_local_files::operation::stream::AsyncLocalFileWriter,
#     bytes: &[u8],
# ) -> Result<qubit_local_files::outcome::LocalWriteOutcome, Diagnostics> {
use qubit_io::AsyncOutput;
let write_error = writer.write_fully_async(bytes).await.err();
let mut commit_result = None;
if write_error.is_none() {
    let mut result = writer.commit().await;
    if let Err(error) = &result {
        let state = error.commit_error().state();
        if error.retryable()
            && state == qubit_local_files::outcome::LocalWriteFailureState::NotPublished
        {
            result = writer.commit().await;
        }
    }
    commit_result = Some(result);
}
let close_error = writer.close().await.err();
if write_error.is_some() || commit_result.as_ref().is_some_and(Result::is_err) || close_error.is_some() {
    return Err(Diagnostics {
        write: write_error,
        commit: commit_result,
        close: close_error,
    });
}
# Ok(commit_result.expect("写入成功后已提交").expect("提交成功"))
# }
# }
```

公开 open operation 同时返回 writer 和 operation handle。等待 settlement 前先关闭并释放 writer，
然后保留报告中的恢复 handle：

启用 `with_create_parent()` 时，仅当本次操作确实创建了父目录后又失败，才将打开失败标记为
`PartiallyApplied`。若父目录原已存在或目标发生冲突，失败可能没有局部效果。

若要尽早回收资源，可以在 settlement 前释放 observer。若要检查最终事实，则按原顺序关闭并释放 writer，
保留 observer 到 settlement 完成，复制 snapshot 后再释放 observer 或返回 snapshot。`Stopped` outcome
可能先于最终事实到达。
若管理器拒绝登记 effect，`effect_record_error` 会报告该失败，observer 仍保留已确认的本地事实。

```rust,no_run
# #[cfg(feature = "async")]
# mod async_example {
# #[cfg(feature = "async")]
# #[derive(Debug)]
# enum OpenOutcome<E> {
#     Succeeded,
#     Failed(E),
#     ChildFailed(qubit_operation::ChildFailureSummary),
#     Panicked(qubit_operation::PanicSummary),
#     Stopped(qubit_operation::StopReport),
#     ExecutionFailed(qubit_operation::ExecutionFailure),
# }
# struct AsyncOpenReport<E, C> {
#     outcome: OpenOutcome<E>,
#     close: Option<C>,
#     traversal: Option<qubit_local_files::LocalResult<()>>,
#     observer: Option<qubit_local_files::LocalResult<()>>,
#     settlement: std::sync::Arc<qubit_operation::SettlementReport>,
#     recoveries: Vec<qubit_operation::RecoveryHandle>,
# }
# async fn example(
#     filesystem: &qubit_local_files::operation::AsyncLocalFileSystem,
#     manager: &qubit_operation::OperationManager,
# ) -> Result<AsyncOpenReport<qubit_local_files::error::LocalFileError, std::io::Result<()>>, Box<dyn std::error::Error>> {
use std::path::PathBuf;
use qubit_local_files::options::{LocalWriteMode, LocalWriteOptions};
use qubit_operation::{OperationOptions, OperationOutcome};

let (opening, fact_observer) = filesystem.submit_open_writer(
    manager,
    OperationOptions::default(),
    PathBuf::from("output.txt"),
    LocalWriteOptions::new(LocalWriteMode::CreateOrReplace),
)?;
let mut opening = opening.into_async();
let (outcome, writer) = match opening.wait_outcome().await? {
    OperationOutcome::Succeeded(writer) => (OpenOutcome::Succeeded, Some(writer)),
    OperationOutcome::Failed(error) => (OpenOutcome::Failed(error), None),
    OperationOutcome::ChildFailed(failure) => (OpenOutcome::ChildFailed(failure), None),
    OperationOutcome::Panicked(panic) => (OpenOutcome::Panicked(panic), None),
    OperationOutcome::Stopped(report) => (OpenOutcome::Stopped(report), None),
    OperationOutcome::ExecutionFailed(failure) => (OpenOutcome::ExecutionFailed(failure), None),
};
let close = if let Some(mut writer) = writer {
    let result = writer.close().await;
    drop(writer);
    Some(result)
} else {
    None
};
let settlement = opening.wait_settlement().await;
let _observer_snapshot = fact_observer.snapshot();
drop(fact_observer);
let recoveries = settlement.recoveries.to_vec();
Ok(AsyncOpenReport { outcome, close, traversal: None, observer: None, settlement, recoveries })
# }
# }
```

排队任务与清理/恢复策略会共同持有 worker owner。最后一个 owner 析构时会停止队列并排空已
接纳任务。如果最后一次释放发生在 worker 自身，该线程不得 join 自己；当前任务结束后，worker
会从已停止的队列循环中退出。平台行为只按记录了对应原生 CI 或本机运行结果的平台报告；在其他
平台上的编译不构成运行时证据。

## 22. Path 与 filename 工具

### 22.1 LocalPaths

`LocalPaths` 负责 scope-aware native path 与 canonical components 转换。它不执行业务 I/O，
但必须使用与 `LocalFileSystem` 相同的虚拟根规则。

```text
impl LocalPaths {
    pub const fn host() -> Self;
    pub const fn rooted() -> Self;

    pub fn from_canonical_components<'a>(
        &self,
        components: impl IntoIterator<Item = &'a str>,
    ) -> LocalResult<PathBuf>;

    pub fn to_canonical_components(
        &self,
        path: &Path,
    ) -> LocalResult<Vec<String>>;
}
```

Rooted 的空 canonical component sequence 表示虚拟 `/`，非空 sequence 产生虚拟绝对路径
`/a/b`，不产生对外 root-relative path。Host conversion 保留平台 root/drive authority。

上述 canonical conversion API 只接受和产生 namespace-absolute path；传入 relative path
返回 `InvalidPath`。相对路径与 PWD 的绑定由有状态 `LocalFileSystem` 负责，`LocalPaths`
不得拥有 PWD，也不得隐式读取进程 current directory。

### 22.2 LocalFileNames

`LocalFileNames` 负责：

- native single-component 校验；
- portable name policy；
- 调用方显式选择的最大 component byte/code-unit 限制；
- 安全随机名称；
- prefix/suffix 与平台保留名称检查。

Filename API 返回 `OsStr`/`OsString`，只有明确的 portable text API 使用 `str`。
最大 component 大小使用 `Option<usize>`；初始值为 `None`，表示不施加库级长度预算，交由
实际 filesystem 返回其客观限制。`with_max_component_bytes(n)` 设置显式限制，
`without_max_component_bytes()` 清除限制。`portable()` 选择字符、separator 和保留名称规则，
不以常见的 `255` 假装所有目标 filesystem 都具有同一上限。

### 22.3 LocalPathCodec

`LocalPathCodec` 提供 native component 与 canonical UTF-8 text 的可逆转换，不解释 URI 或
provider hierarchy：

- 合法、非 control Unicode scalar 原样保留；
- `%`、control byte、无效 UTF-8 byte 和 Windows WTF-8 非配对 surrogate 使用 uppercase
  `%HH`；
- decode 后重新 encode 必须与输入完全相等；
- lowercase escape、不必要 escape、alias 和 malformed escape 一律拒绝；
- Unix 任意非 NUL filename byte 必须无损 round-trip；
- Windows native UTF-16 必须无损 round-trip；
- 不支持稳定无损转换的平台返回 `UnsupportedNativeEncoding`，不得 lossy fallback。

Codec 只处理单 component text。Decode 后是否包含 separator、root、prefix、`.` 或 `..` 由
调用该 codec 的 filename/path context 继续验证。

## 23. 与 qubit-fs-local 的契约

`qubit-fs-local` 只承担抽象层转换：

```text
qubit_fs::spi::Request
  → canonical logical path / abstract options
  → LocalFileSystem virtual path / native options
  → local outcome / failure / resource
  → qubit_fs outcome / error / session
```

具体要求：

- `qubit-fs` 的绝对逻辑 `/a/b` 映射为 local filesystem 虚拟绝对 `/a/b`；
- Rooted adapter 不剥离开头 `/`，不维护第二套 root-relative 坐标；
- `qubit-fs` 当前只接收 absolute logical path，因此 adapter 通常保持 local filesystem PWD
  为 `/`；
- Local provider defaults 直接配置到其 `LocalFileSystem` 实例，不另存
  `list_defaults`/`copy_defaults`；
- 单次 abstract request 转换成完整 native Options，并调用 `*_with_options()`；
- `LocalDirectoryEntry::path()` 已是完整虚拟绝对路径，adapter 不重新拼接 listing root；
- copy/rename/writer/temp 的 typed failure state 必须无损映射；
- codec 和 Windows/Unix native component 逻辑只存在于 `qubit-local-files`。

Provider identity、registry、URI、user metadata 和远程 capability 仍属于 `qubit-fs` 层。
Non-exhaustive native variants 由 adapter 保守处理；adapter 仓库或独立集成 job 负责编译和测试
adapter 与本 crate 的兼容性。本 crate CI 只验证当前 crate。

适配器必须将 `CopyMode::File` 映射为 `LocalCopySourceMode::Entry`，`Tree` 映射为
`Tree`，`Auto` 映射为 `Auto`。已经解析的 `Auto` 请求必须覆盖 native defaults 中的
Entry/Tree 模式，同时保留独立的资源预算。

### 临时资源失败适配

native crate 本身不依赖 facade。adapter 接收两个原生状态轴，先从具名 parts 将保留资源
放回 slot，再构造 portable error。
persist 与 keep 使用相同映射：

| 原生 publication | 原生 source | Portable `PersistFailureState` | 本次目标副作用 |
| --- | --- | --- | --- |
| `NotPublished` | `Owned` | `NotPublished` | `Unchanged` |
| `NotPublished` | `Released` | `NotPublishedSourceReleased` | `Unchanged` |
| `NotPublished` | `Indeterminate` | `NotPublishedSourceIndeterminate` | `Unchanged` |
| `NotPublished` | `CleanupRequired` | `NotPublishedSourceCleanupRequired` | `Unchanged` |
| `Published` | `CleanupRequired` | `PublishedSourceRetained` | `Applied` |
| `Published` | `Released` | `PublishedSourceReleased` | `Applied` |
| `Published` | `Indeterminate` | `PublishedSourceIndeterminate` | `Applied` |
| `Indeterminate` | * | `Indeterminate` | `Indeterminate` |
| `Published` | `Owned` | `Indeterminate` | `Indeterminate` |

`Published + Owned` 违反原生不变量，须测试证明不可达；适配边界仍将它和未来未知组合
保守映射为 Indeterminate。原生重复 persist 可以产生 NotPublished + CleanupRequired，
不能因 facade 通常阻止调用就丢弃此组合。表中 effect 只描述本次目标发布，不是父目录创建
或源清理等全部动作的合成事务效果。

`NotPublishedSourceIndeterminate` 与 `PublishedSourceIndeterminate` 使 facade 生命周期
保持 Indeterminate，普通 cleanup 错误或错误目标参数不能恢复 Owned，也不能把不确定性改为
CleanupRequired。`NotPublishedSourceCleanupRequired` 保留 CleanupRequired。
facade 在拒绝重试和清理时必须保留之前确认的 `publication_target`。清理成功后，已有确认
目标则保留 PublishedSourceReleased；没有历史目标且未发布时为 NotPublishedSourceReleased。
同步临时文件、同步临时目录与异步临时文件全部遵循这些规则，取消继续采用现有保守处理。
`qubit-mime` 按路径暂存仍使用显式 close/cleanup，并分别保留主失败与清理失败，不要求改用 persist。

## 24. 直接应用使用方式

### 24.1 配置一个 Rooted 应用文件系统

```rust,no_run
use std::path::Path;
use qubit_local_files::LocalFileSystem;
use qubit_local_files::options::LocalCopyOptions;
use qubit_local_files::options::LocalListOptions;
use qubit_local_files::policy::LocalSymlinkPolicy;

let mut filesystem = LocalFileSystem::rooted(Path::new("/srv/app"))?;
filesystem.set_symlink_policy(LocalSymlinkPolicy::FollowWithinScope)?;
filesystem.set_default_list_options(
    LocalListOptions::new()
        .with_recursive()
        .with_max_entries(100_000),
)?;
filesystem.set_default_copy_options(
    LocalCopyOptions::new().with_max_bytes(1 << 30),
)?;
filesystem.set_current_directory(Path::new("/workspace"))?;

let walker = filesystem.list(Path::new("assets"))?;
for entry in walker {
    let entry = entry?;
    // entry.path() 是可直接回传的虚拟绝对路径。
    let metadata = filesystem.metadata(entry.path())?;
    assert_eq!(metadata.kind(), entry.metadata().kind());
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

### 24.2 单次完整覆盖

```rust,no_run
# use std::path::Path;
# use qubit_local_files::LocalFileSystem;
# let filesystem = LocalFileSystem::host()?;
let options = filesystem
    .default_copy_options()
    .clone()
    .with_max_bytes(16 * 1024 * 1024);

filesystem.copy_with_options(
    Path::new("input.bin"),
    Path::new("/archive/input.bin"),
    &options,
)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

显式 Options 是本次完整配置；实例的其他 copy defaults 不会隐式合并回来。

## 25. 内部组件边界

建议的职责边界如下；具体文件名可以演化，但不得重新混合职责：

```text
LocalFileSystem facade
├── instance configuration
│   ├── PWD
│   ├── symlink policy
│   └── operation defaults
├── virtual path resolver
│   ├── absolute/relative
│   ├── dot/parent normalization
│   ├── root escape
│   └── native component validation
├── authority core
│   ├── Host authority
│   └── Rooted single-handle authority
├── operations
│   ├── metadata/read
│   ├── writer publication
│   ├── lazy walk
│   ├── copy
│   ├── create/delete/rename
│   └── temp/persist
├── structured outcome/error
└── platform
    ├── Unix descriptor-relative primitives
    └── Windows handle-relative primitives
```

公共 facade 不包含平台 `cfg` 状态机。Unix/Windows module 只实现 primitive，不复制 copy、
writer、persist 等业务状态机。

确定性 fault injection 只通过唯一的 `test-support` feature 提供；该 feature 默认关闭，不属于
应用 API。私有 contract tests 位于 `src/tests`，只在 crate 自身 test build 中编译。项目不再
提供第二个 public “internal test” feature，也不公开 re-export 私有实现契约。测试 hook 不能
改变 production 对象的正常 state model。

### 临时资源核心与删除调度

私有 `LocalTempResourceCore` 集中管理路径、后端、生命周期、链接策略和创建 PWD，负责
身份验证、sandbox 释放、公开源状态投影与错误快照。Host backend 独占 Host identity，
Rooted backend 独占 Rooted identity，避免顶层双 Option 身份组合。
文件 wrapper 保留文件句柄、close 和文件同步；目录 wrapper 保留 descendant 与清理限制。
core 不持有可选文件句柄，也不通过目录/文件布尔参数合并全部事务。
内部 Owned、SandboxPending、Released、Indeterminate 唯一映射到公开源资格。

目录清理在身份验证后调用共享后序删除调度器。Rooted 删除 adapter 借用资源保留的根句柄，
不按 diagnostic path 重建 root；Host adapter 使用创建绑定的路径。复用 metadata/open/next/remove
边界，不额外构造完整 LocalFileSystem。文件/目录专属发布步骤保留在对应 wrapper。
不改变其它 reader/list API 的排序需要，也不让临时清理退回完整收集排序。

### 共享复制调度契约

遍历栈只由共享调度器维护。调度器一次构造子条目坐标，检查深度与期限，并在 backend
处理之前对每个后代条目扣减一次预算。请求根由操作入口计数一次，剩余条目预算再交给
目录树流水线。`CopyTreeBackend::process_entry` 返回 `None` 表示处理完成或跳过，
返回 `Some(Frame)` 表示进入一个子目录；backend 不能直接修改遍历栈。

backend 负责原生 I/O、发布操作、经 `CopyBudget` 扣减实际字节，以及由 frame 持有的
目录读取器 permit。统计必须记录已经完成的副作用，即使之后发生错误也不能丢失。
`finish_frame` 在后代完成后保存目录元数据；失败会释放当前 frame 和全部祖先 frame。
释放资源只关闭读取器并归还 permit，不回滚已经发布的目标数据。

### Staged tree validation

默认发布选项（无 validation、`file_sync = NotRequired`、保留访问策略且不设置 owner policy）下，
`LocalStagedDirectory::publish_new()` 只做 identity 与发布检查，不递归扫描 stage。validation 会在修改前遍历完整目录树；
发布时请求 `Preferred` 或 `Required` 文件同步会按所选限制遍历普通文件，`NotRequired` 跳过此阶段。
`sync_tree_with_options()` 是单独的完整树遍历。访问策略也会遍历待修改条目；精确 owner policy 默认最多保留
256 个子项 identity 和管理句柄，显式 `max_entries` 会替换此上限。
`verify_entries()` 将观测到的条目集合与 expected 集合精确比较，不受顺序影响；两边的路径都必须唯一。
输入集合中的重复路径（即使 kind 不同）返回 `InvalidOptions`；如果遍历观察到同一路径多次，则返回
`RequirementNotMet`。验证按单遍遍历索引 expected set，不为遍历额外构造拥有型
副本；索引前先计入 expected path 的原生编码字节。字节预算约束逻辑路径字节，不是进程总堆内存上限，
不覆盖哈希桶和分配器开销。遍历与索引共同受条目数、深度、路径字节、打开目录数和 deadline 限制。
有限深度下发现超深条目会失败，不会静默截断。链接只按链接条目观测，不跟随目标，
也不展开通过 alias 可见的子项；特殊条目默认允许，只有显式拒绝规则才会失败。观测可检测已检查条目
的 identity 变化，但不是抵御并发修改的原子快照。
显式 expected entries、配置的 exact entries 和异步发布器生成的 manifest 按相对路径与条目类型匹配；
异步发布始终生成并验证该 manifest，包括空 manifest。多个 manifest 冲突时返回 `InvalidOptions`；
彼此一致的 manifest 与实际观测树不匹配时返回 `RequirementNotMet`。
默认同步发布只检查 stage 根目录；显式传给 `verify_entries()` 的 expected slice 仍执行精确比较。
异步暂存树发布接纳前至少预留 5 个原生句柄，用于私密 stage 创建和验证。owner access policy 或最终访问权限
变更会提高峰值，以便保留暂存条目句柄；Windows 还需额外的 root handle。接纳请求必须同时满足操作句柄上限和
executor 共享池容量；若返回 `CapacityExceeded`，错误会保留原始请求。调用方可提高过小的配置上限，或等待并发
操作归还共享句柄后重试。

## 26. 验证策略

### 26.1 API contract tests

- Host/Rooted 使用相同方法集合；
- getter 返回实际实例默认 Options；
- setter 成功后普通方法使用新默认值；
- 直接操作的 `*_with_options()` 使用传入的完整值；组合读取分别测试嵌套选项存在和
  缺省两种情况，并验证缺省时的继承行为；
- 构造和 setter 失败保持对象原状态；
- compile examples 覆盖所有主入口。

### 26.2 Path property tests

至少覆盖：

- `/`、`.`、`""` 与不同 PWD；
- absolute/relative 等价关系；
- `a/./b`、`a/../b`、重复和末尾 separator；
- 每一种越过虚拟根的 parent 序列；
- 两路径操作使用同一 PWD snapshot；
- Unix 非 UTF-8；
- Windows drive、root-relative、prefix、UNC/device policy；
- canonical component round-trip；
- PWD 修改失败不改变状态。

Rooted 规范化器适合使用 table-driven 和 property-based 测试：任何成功结果必须是
namespace-absolute、不含 `.`/`..`，再次规范化保持不变。Host 绑定应保持原生组件，
由 std/native 对照测试验证实际访问对象，不能对 Host 强加无点组件的不变量。

### 26.3 Rooted authority tests

- absolute virtual path 映射到 root handle 后代；
- diagnostic root rename/replacement 不重定向操作；
- 构造期间只形成一个 authority；
- lexical parent escape 返回 `InvalidPath`；
- absolute symlink target 从虚拟 `/` 解析；
- relative symlink target 的 `.`、`..`；
- symlink/reparse escape 与循环；
- platform primitive unavailable 时明确 Unsupported；
- 不存在 canonicalize-prefix authorization fallback。

### 26.4 Clone 与生命周期 tests

- clone 共享 Rooted authority；
- Rooted clone 的虚拟 PWD、symlink policy 和默认 Options 独立；
- 进程 current directory 改变会被已有 Host instance 的后续相对操作观察到；
- Reader、Writer、Walker 不受后续 PWD 修改影响；
- temp persist/persist_with 拒绝相对目标，persist_at 使用显式 base，不受后续 PWD 变化影响；
- filesystem drop 后已打开资源仍遵循创建时 authority。

### 26.5 Operation state tests

- writer 每个 commit/abort/failure state；
- publish 成功但 durability 失败报告 Published；
- copy 四种 failure state、partial stats、staging cleanup failure；
- hard-link alias、self-copy 和 destination-inside-source；
- rename 成功后 durability 失败报告 Renamed；
- walk 显式 depth/entries/name-bytes/open-directories/deadline；
- 无显式预算时不存在固定库内 cap；
- temp 每个 persist/cleanup/keep/identity-replacement state；
- Rooted `/` 的允许与禁止操作矩阵。
- delete_file/delete_directory 的普通文件、实体目录和最终符号链接类型契约；
- 基础错误的 `cause_kind()` / `effect_state()` 查询，其中 `None` effect 不得解释为
  `Unchanged`；
- Rooted 无链接深路径的解析计数与深度 1、8、32、64、128 的 Host/Rooted benchmark；
- Unix 默认与 `test-support` 的 vectored read 路径，以及 Windows 顺序回退的进度规则。

### 26.6 跨平台验证

- Linux、Windows、macOS runtime tests；某项代码被 `cfg` 排除或筛选后显示 0 tests，不构成该平台证据；
- Windows 暂存清理及所选 LF-10 sealed cleanup 测试已有 Windows Server 2025 NTFS 历史原生结果，revision 为
  [`251e103bd9c60bf749e60453e688cf9ac4bde6f2`](https://github.com/qubit-ltd/rs-local-files/commit/251e103bd9c60bf749e60453e688cf9ac4bde6f2)：默认与 `--all-features` 配置下各 3 项暂存测试通过；sealed cleanup 在默认配置下 7/7、在 `--all-features` 配置下 11/11。该记录不证明实施基线 `c5639417080648da263216f698893c3a6c3c7f2d` 的覆盖。T3/T4 恢复、条件打开和 LF-09 私有资源行为不在该记录范围内，详见 [Windows 暂存与清理证据](review-rlf4-windows-staging-cleanup-evidence.md)。Linux 筛选执行 0 个 Windows 测试、Windows GNU `cargo check --lib` 只能证明可编译；
- FreeBSD 暂不支持；原生 workflow 只检查编译和少量兼容性合同，不运行完整行为套件。详见 [FreeBSD 兼容性说明](freebsd-compatibility.zh_CN.md)。
  Linux CI 检查 Android `armv7-linux-androideabi` 目标。具备原生 Android shell 和可写临时目录时，有限套件还会运行结构化错误与 reader I/O 测试；这些检查均不构成 Android 通用协议支持声明；
- `cargo test --all-features`；
- `cargo clippy --all-targets --all-features -- -D warnings`；
- README 和用户指南示例作为编译测试。

Host/Rooted lifecycle fuzz targets 必须使用进程级唯一 sandbox、有限 collision retry 和 RAII
cleanup，不依赖机器上的 ambient path。本 crate 的 CI 只验证本 crate；各下游 crate 自行验证
其行为和集成。项目 coverage 配置不得豁免整个文件；状态机分支应通过公开行为、crate-private
contract 或窄范围确定性 fault injection 覆盖。

测试必须验证可观察行为和真实操作结果，不能只验证字段 getter 已保存某个值。

临时资源回归须覆盖 Host/Rooted × 文件/目录四组合：源替换后为 NotPublished + Indeterminate，
replacement 在显式 cleanup 被拒绝和 Drop 后仍存在；随后非法目标不能恢复资格。
no-replace 冲突验证 Owned 与恢复；发布后同步失败用确定性 test-support 注入，断言 Published +
CleanupRequired、已发布目标保留与 sandbox-only 清理。预算测试覆盖空/宽/深树、子链接、
部分删除、sandbox 失败、零值边界、每次 fresh budget、Drop 沿用限制和同一次 deadline 不重启。
严格 descendant 回归分别验证 `a/b` 成功，`a/../b`、字面 `a/./b` 和空路径失败。
生命周期 fuzz 限制步数和树规模；独立 scratch parent 由 harness 最终回收，避免 guard 合理
放弃删除后泄漏。性能矩阵涵盖 Host/Rooted 的新建/替换、元数据/耐久性策略与 4 KiB、1 MiB、
16 MiB payload；清理覆盖 10,000 子项宽树与 64 层、每层 4 文件的深树，分别用无界和容纳
fixture 的显式限制。setup/最终回收在计时外，不设置抖动墙钟门槛。平台运行结果须以实际
CI 记录为准，CI 配置本身不证明本次修改通过。

## 27. 安全保证与明确限制

### 27.1 保证

在受支持平台和有效 Options 下，本库保证：

- Rooted operation 从唯一已打开 root authority 执行；
- 输入路径不能通过 lexical `..` 越过虚拟根；
- Rooted symlink absolute target 被重新锚定到虚拟根；
- `FollowWithinScope` 不访问 root namespace 外的 name；
- 诊断路径不作为 authority；
- 显式 Options 不受隐藏实例 hard cap；
- Required guarantee 不静默降级；
- 已知部分成功通过 typed state 报告；
- native filename 不经 lossy UTF-8 转换。

### 27.2 不保证

本库不保证：

- 绕过调用进程的 OS 权限；
- 阻止 Rooted 后代中的 mount point；
- 不受信任并发写入者下所有跨平台 TOCTOU 都可消除；
- diagnostic Host path 在 rename 后仍有效；
- `Preferred` requirement 一定实现；
- 操作系统报告 success 后物理介质绝不丢失数据；
- 不设置资源预算的调用一定只消耗有限应用资源；
- 同一个可变 `LocalFileSystem` 可以无外部同步地由多个线程配置。

## 28. 设计完成条件

实现被视为符合本设计，必须同时满足：

1. 公共 API 与第 6 节一致；
2. Options 选择满足完整替代规则；
3. Host 按操作读取进程 PWD，Rooted 具有实例虚拟 PWD；
4. Rooted absolute path、`.`、`..`、absolute symlink target 和 root escape 满足本文；
5. Rooted 只有一个 authority；
6. 所有公开资源身份路径使用虚拟绝对坐标；
7. copy、rename、writer、temp 的结构化状态无损；
8. 无调用方未设置的业务资源上限；staged-directory owner-access policy 的 256 个子项、mutation 前
   安全默认是本文明确记录的局部例外；
9. `qubit-fs-local` 不重复 path/authority/default-option 逻辑；
10. 第 26 节验证矩阵在声明支持的平台通过。

本文是 `qubit-local-files` 的长期设计基线。新增 API 或改变行为时，应先判断是否仍满足上述
原则和不变量；若需要改变本设计，应同步修改本文、公开文档和 contract tests。

## 29. 本轮重构支持矩阵（2026-10-28）

本节是截至 2026-10-28 的历史快照，不是当前 revision 的平台验证报告。后续 Windows
access 证据记录在 [RLF5-Q01 Windows access evidence](review-rlf5-windows-access-evidence.md)。
该仓库证据记录了实现 revision `5291d57ab1889b80559283610d0bb5f9f671d279` 上的 Windows Server 2025
NTFS 原生 CI（Rust 1.94.0，默认与 `--all-features`）：精确 DACL 应用、只读属性与 ACL 转换、
预先存在只读属性时的 owner-policy 转换、子项修改后部分失败及 stage 恢复，以及临时和 staged 资源的显式清理。
所列五项 access transition 与部分失败回归、精确 DACL 检查均在两种 feature 配置下运行。
该证据不能证明当前文档 revision 的行为，也不表示所有 Windows 场景均已通过；Darwin、FreeBSD
及不支持的 Windows 发布状态保持独立。链接记录列出了 workflow 和 job 日志；本摘要依据该仓库证据记录。

本表记录 L01—L05 重构的已接受实现状态，不代表所有原生平台运行测试都已通过。
`GateResult::Blocked` 是报告状态，不是公开 Rust 类型。

| 项目 | 当前状态 | 边界 |
| --- | --- | --- |
| L01 Windows Rooted `Content` 条件发布 | 仍不支持；`GateResult::Blocked` | Windows 原生相对发布和恢复协议通过 gate 后才能开放。TxF 只是候选方案，不是已实现能力。 |
| L02 解析额度与 policy hook | 实现已接受 | `None` 不增加调用方额度；`0` 是实际零额度。子级采用更严格的配置并组合 policy。Unix 按 native bytes 计长，Windows 按 UTF-16 code unit × 2。 |
| L03 安全观测 | 实现已接受，但原生平台证据仍有缺口 | 查询使用已保留对象。Darwin ACL 解释为 `BLOCKED_DESIGN`；Windows 原生观测运行覆盖为 `BLOCKED_PLATFORM`，不能记作原生 PASS。 |
| L04 精确 owner access policy | 实现已接受，但原生测试仍有缺口 | Linux 有实现覆盖；macOS、Windows 原生 owner-policy 测试仍为 `BLOCKED_PLATFORM`。必须显式提供精确 Unix mode 或 Windows mask。 |
| L05 解析 policy hook | 实现已接受 | 在访问前校验路径组件与原始 symlink target；hook 只能做纯校验，调用次数不固定。 |
| 条件发布支持同步（T11/T12） | `BLOCKED_DEPENDENCY` | Windows gate 解除前，Windows Rooted `Content` 在 capability、validation、backend 各层仍保持 `Unsupported`。仅当所选条件发布协议无法提供 Required namespace durability 时才拒绝；Linux 和 macOS 在配置有效且运行时文件系统条件允许时可以尝试。 |

条件发布方面，Linux 和 macOS 的 Host 与 Rooted 支持有效配置下的 `Absent` 和 `Content`，仍受 mode、symlink、耐久性及文件系统条件约束。
其他 Unix 的 `Content` 保留 `Unsupported` 合同；`Absent` 有独立能力，不能据此推断支持 `Content`。
Windows 的 Host 和 Rooted 支持 `Absent`；Host `Content` 仅在 `PreserveExisting` 下支持。Rooted `Content` 与
Host `Content` 配合 `UseStaging` 仍不支持。`Append` 与 `Content` 配合 `CreateNew` 不支持。Windows 对应的
条件发布协议不支持 Required namespace durability。Linux 和 macOS 在所选协议、有效配置与运行时文件系统条件允许时可以尝试
Required namespace durability；`CanAttempt` 只表示实现会尝试，不保证具体文件系统一定接受原生操作。

T03 的 Host 临时创建失败与恢复 owner 用例已执行完成；这只构成 Host 测试证据，不代表 Windows 原生行为已验证。按本设计记录当时的状态，FreeBSD workflow 已配置在两种 feature 设置下运行本 crate 完整测试，runner 结果仍待取得。后续平台状态见下文更新。

LF-Q01 已确认并修正：`LocalCopyOutcome` 的 metadata preservation 表示已复制条目实际应用的策略；完全跳过时为
`None`，成功复制仍报告应用的策略，混合树的结果只针对已复制条目。LF-Q02 有 FreeBSD 源码证据表明属性列表探测与
读取是分开的调用，因此属性列表可能在两次调用之间增长。本轮没有运行私有模型测试，也没有在 FreeBSD 原生环境验证
该场景，无法确认支持的文件系统上是否会出现此情况，也不能据此决定是否需要生产行为修正。该疑点仍未验证且保持开放；
现有平台支持级别不变。

2026-10-30 实施核查：当前主机为 Linux（`Linux starfish-personal-os 7.0.0-38-generic`，x86_64），没有
`freebsd-version` 或原生 FreeBSD runner。`x86_64-unknown-freebsd` 全特性 cross-target check 编译成功，但不能证明
`extattr_list_fd` 的运行时行为。本轮没有收集 FreeBSD 内核版本、文件系统类型、user xattr 支持或原生 probe/read 结果。
因此 LF-Q02 保持 `BLOCKED_PLATFORM`，没有修改生产 xattr 算法。

早期 RLF-20261031-Q01 fixture 记录了一项历史未知：当时的环境无法把符号链接权限与 referent 权限分开设置，
也没有 Windows 原生运行结果。当前行为已在 revision
[`5649547090afd7571ec586b64941072ba488270c`](https://github.com/qubit-ltd/rs-local-files/commit/5649547090afd7571ec586b64941072ba488270c) 明确：对单个 symlink `Entry` 请求保留 portable permissions，
Host 和 Rooted 都会在创建目标 parent 前返回 `RequirementNotMet`。混合目录树复制时会复制链接条目，
但不会把 referent 的权限应用到链接上；普通文件仍按请求保留权限。当前合同由
[`tests/symlink_copy_requirement_tests.rs`](../tests/symlink_copy_requirement_tests.rs) 和
[`tests/symlink_copy_permissions_tests.rs`](../tests/symlink_copy_permissions_tests.rs) 覆盖。这不代表所有平台都能原生保留链接自身权限；
历史 fixture 的限制描述的是当时的证据范围，不是当前 API 行为。

后续状态更新（2026-10-31）：FreeBSD 14.3 CI run 41173303438 暴露了复制、重命名、持久化、metadata 和树发布路径的
不支持问题，以及 all-features 下 8 个 doctest 失败。FreeBSD 现标记为暂不支持；完整失败清单和调整后的原生检查见
[FreeBSD 兼容性说明](freebsd-compatibility.zh_CN.md)。

[当前源码 CI workflow](../.github/workflows/ci.yml) 会先准备清单声明的本地 path 依赖，再通过
`.infra/project-ci-check.local.sh` 运行普通锁定源码套件。该入口会启动托管基础设施 hook，依次执行
lock、build、test 和文档检查；普通源码选择器排除 package validation。如清单声明 path 依赖，先运行
`./.infra/bin/prepare-local-path-dependencies.sh` 准备，再用 `./.infra/project-ci-check.local.sh` 执行 lock、build、test 和文档检查；该直接入口不获取 `ci-check.sh` 包装器的锁。非 GitHub-hosted 环境运行 `./.infra/bin/ci-check.sh` 时要求 `PATH` 中有 `flock`；同一工作树已有检查持锁时会报错退出。workflow 还会单独运行 `.infra/bin/ci-source-extra.sh` 中的托管附加检查和平台专属步骤。
历史 revision
[`2b4e68f28267bddb1e1015b9f2d3d99f2e2e65ca`](https://github.com/qubit-ltd/rs-local-files/commit/2b4e68f28267bddb1e1015b9f2d3d99f2e2e65ca) 中，`conditional-write.yml` 只在 `windows-latest` 为 Windows rollback recovery contract check checkout
`rs-json` 和 `rs-redact`；该测试命令只运行 `rs-local-files`。workflow 的其他步骤会另行准备跨仓库源码，
checkout 使用 `ref: main`，没有固定同级仓库 revision。跨仓库源码集成检查在
[`600c02062ec5b561f1520f8b9e711306c76f48c1`](https://github.com/qubit-ltd/rs-local-files/commit/600c02062ec5b561f1520f8b9e711306c76f48c1) 移除。revision
[`5ecc8069d52e134c2de652d43a6851242fe283d1`](https://github.com/qubit-ltd/rs-local-files/commit/5ecc8069d52e134c2de652d43a6851242fe283d1) 将 verify-only 检查路由到 lock、build、test 和文档套件。当前普通源码入口仍是 `./.infra/project-ci-check.local.sh`，包含 lock、build、test 和文档检查，不包含 package validation；workflow 托管的附加检查由 `.infra/bin/ci-source-extra.sh` 单独运行。package validation 仅由 [`release-package.yml` workflow](../.github/workflows/release-package.yml) 执行（`workflow_dispatch`）。历史记录只适用于标注的 revision，当前行为以链接的 workflow 和脚本为准。Darwin ACL 与 Windows 安全观测/owner policy 仍按上表标为待验证；编译成功不能替代原生运行证据。

## 30. 暂存目录树同步与发布

`sync_tree_with_options()` 始终遍历完整 stage，并在公开入口捕获一次 `Instant`；文件同步、递归观察、目录同步、stage 根目录和创建它的 parent 共用此期限。内部阶段不得重启预算。期限检查采用协作式方式，无法取消已经进入执行的操作系统调用。超时会阻止后续同步操作，但不会撤销已经完成的同步。发布选项 `file_sync = NotRequired` 会跳过文件同步遍历；`Preferred` 和 `Required` 会按所选限制枚举普通文件。深度上限若会漏掉条目就会报错，不会部分成功；待处理路径字节预算只计算遍历保留的编码路径，不包括分配器开销。

完整树同步先处理普通文件，再按目录深度从深到浅同步子目录，最后同步 stage 根目录和创建它的 parent。操作期间会复核条目和目录 identity，但遍历无法对抗并发命名空间修改，也不构成原子快照。调用方应在同步前完成内容与权限修改；之后任何内容、名称或权限变更都要求重新同步受影响部分。

树发布将文件同步与命名空间耐久性作为独立选项。先前的 `sync_tree_with_options()` 不会记录到后续发布结果的 `file_synced` 字段。Required 命名空间耐久性会在修改 stage 前按静态 rename 能力校验，但仍可能遇到运行时文件系统错误。成功的耐久性结果描述操作系统同步协议，不证明存储硬件已物理持久化数据。


### 目录树发布访问选项契约

`LocalTreePublishOptions::with_access()` 与
`with_owner_access_policy()` 分别设置独立字段。任何一个 builder 都不会清除另一个字段，因此调用顺序无法消除冲突。

| `owner_access_policy` | `access` | `publish_new()` 结果 |
| --- | --- | --- |
| `None` | 任意受支持的值 | 保持现有访问策略行为 |
| `Some(policy)` | `Preserve` | 应用精确 owner policy，仍受平台能力和值校验约束 |
| `Some(policy)` | 非 `Preserve` | 修改前返回 `InvalidOptions`；保留 stage，mutation 为 `NotStarted`，publication 为 `NotPublished` |

该组合由 `LocalStagedDirectory::publish_new()` 检查，不在构造 options 时校验。调用方可先读取
`LocalTreePublishError` 的 `cause()`、`mutation_state()` 和 `publication()`，再通过
`into_parts()` 接管可选 stage 与保留资源。取回的 stage 必须显式清理或调用 `retain_in_place()` 保留。
此契约不引入 fallible builder，也不改变发布方法签名。

`mutation_state()` 记录尝试过的树内容、访问元数据或命名空间修改，不报告发布结果。因此，修改权限后
no-replace 安装发生冲突时，mutation 可以是 `Started`，同时
`LocalTreePublication` 为 `NotPublished`。单独的同步操作不算命名空间变更。

### 访问观测的获取契约

公开访问事实的调用链为
`LocalFileSystem::open_observed_reader()` →
`LocalObservedReader::security_observation()` →
`LocalSecurityObservation::access()` →
`LocalAccessObservation::unix()` / `windows()`。调用方必须检查每一层 `Option`。access 为 `None` 表示没有可用访问事实；平台 accessor 返回 `None` 表示该平台事实不可用。`Optional` 仍会尝试查询，不会屏蔽权限拒绝、I/O、格式错误或身份变化错误。不同字段分别查询，因此结果只是观察事实，不是授权结论或原子快照，也不保证未来仍可访问。

对文件系统事实查询而言，Linux/macOS 以外的 Unix 目标在 `Optional` 下返回 `None`，在 `Required` 下返回 `RequirementNotMet`；identity 和 link count 仍单独观测。明确未实现的查询与已支持查询发生 I/O 错误是两种情况。
## RLF2 实施状态

Snapshot builder 从 `LocalReadOptions::new()` 开始，不继承 filesystem defaults；调用方可显式复制默认配置。超过 snapshot 字节上限会返回 resource-limit 错误，前后括界观测不保证并发内容变化下的原子性。固定目录句柄 observed read 保留原始逐组件路径配方。累计写入字节使用 `u64`，单次 I/O 长度仍为 `usize`。

RLF2-Q02 已证实并修复：通过保留父目录执行 no-follow identity 验证。Windows 暂存清理及所选 sealed cleanup 测试已有 Windows Server 2025 NTFS 历史原生结果，revision 为 [`251e103bd9c60bf749e60453e688cf9ac4bde6f2`](https://github.com/qubit-ltd/rs-local-files/commit/251e103bd9c60bf749e60453e688cf9ac4bde6f2)：两种 feature 配置下暂存各 3 项通过；sealed cleanup 在默认配置下 7/7、在 `--all-features` 配置下 11/11。该结果没有证明实施基线 `c5639417080648da263216f698893c3a6c3c7f2d` 的原生覆盖，详见 [Windows 暂存与清理证据](review-rlf4-windows-staging-cleanup-evidence.md)。RLF2-Q03/RLF3-Q01 遵循当前 Windows 枚举 fail-closed 合同：无法重新打开独立目录句柄时，枚举返回 `Unsupported`。独立历史记录称源码版本 `daa0e0282a575885c904182cc1c456ba2e28329f` 的原生 Windows 精确测试在两种 feature 配置下各执行 1 项并通过；日志未记录卷类型或相关账户权限，也未取得当前版本原生日志，因此不能外推。详见 [Windows 枚举证据](review-rlf3-windows-evidence.md)。当前合同不要求历史六次 fallback 游标测试。既有 FreeBSD 暂不支持及 Windows Rooted Content 不支持状态保持不变。

RLF3-001 将同一个复制开始时间贯穿固定句柄路径验证与复制后端；源、目标解析使用复制 deadline 与 binding deadline 中较紧的期限。RLF3-002 曾将 `qubit-operation` 固定到 `../rs-operation` 的指定 SHA。当前 `qubit-atomic` 使用本地路径 `../rs-atomic`；已发布的 `qubit-operation`、`qubit-io`、`qubit-budget`、`qubit-redact` 等依赖来自 crates.io。FreeBSD 14.3 job 安装 `python311`，通过 `RS_INFRA_PYTHON` 选择 `/usr/local/bin/python3.11`，确认 `tomllib` 可导入后，才准备清单声明的 path 依赖并执行 `cargo fetch --locked`。Python CI 核对当前 registry 来源，并在清单声明 path 依赖时要求先准备。历史同级 checkout pin 指引仅适用于注明的 revision。旧 conditional-write workflow 及其重复 pin 已在 `600c02062ec5b561f1520f8b9e711306c76f48c1` 删除，不应再更新或引用该失效入口。RLF3-003 为指定的三个 options 类型补充可执行类型级示例。RLF3-Q01 延续 RLF2-Q03 的当前 fail-closed 合同；历史记录称指定源码版本的两种 feature 配置均有原生 Windows 测试通过，但当前版本尚无原生证据，且卷类型和相关账户权限未知，详见 [Windows 枚举证据](review-rlf3-windows-evidence.md)。当前合同不要求历史六次 fallback 游标测试。
