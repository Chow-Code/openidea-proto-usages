# Proto Usages for OpenIDEA

支持标准 Protobuf 生成的 Go、Java 和 C# 代码。在可信项目里，对 `.proto` 的消息名、字段名、枚举类型名或枚举值用 **Ctrl+左键** 或 **查找用法**，可以查到业务代码。也可以把光标放到协议符号上，执行 **Find Generated Code Usages**，用相应的语言服务器查询生成声明的引用。要查询的生成源码需要能从当前项目访问。

| 语言 | 从业务代码返回 `.proto` 的常见用法 |
| --- | --- |
| Go | 包限定的消息类型和枚举常量、有明确类型的结构体字面量字段 |
| Java | 消息类型、限定名称的枚举值、显式类型变量的字段访问方法、常见 `newBuilder()` / Builder 调用。支持 `java_outer_classname` 和 `java_multiple_files` |
| C# | 消息类型、限定名称的枚举值、显式类型属性访问、`var` 加显式 `new`、对象初始化。支持 `csharp_namespace` 和嵌套 `Types` |

反向导航依赖源码里能识别的类型。复杂的类型推断、动态访问和部分自定义生成器可能需要用 IDE 的语言服务器查询。字段编号用于区分同一个消息里的字段，每条关联也包含生成类型的完整名称。

## 构建与安装

在装有 Rust 的 PowerShell 里执行 `./build.ps1`。可在 MSVC 开发者 PowerShell 里执行 `./build.ps1 -Test` 跑测试。要运行真实生成产物的测试，在运行前把 `PROTO_USAGES_TEST_PROTOC` 设为 `protoc` 的可执行文件路径。

通过 OpenIDEA 的 **Settings → Plugins → Install Plugin from Package File** 选择 `dist` 中带版本号的 ZIP。插件针对 OpenIDEA v0.1.60 构建。

## 实现位置

- `src/generator.rs` 由协议符号定位生成声明。Go 使用 Protobuf 字段标签。
- `src/managed.rs` 处理 Java 和 C# 的包、命名空间、类型以及字段访问方法。
- `src/native_index.rs` 和 `src/managed_index.rs` 把源协议和业务代码接入 OpenIDEA 的导航索引。
