//! 工具文档强校验门禁（ADR-0016 决策 2 / GATES 台账）：生成器真启动插件读运行时
//! 定义；漂移即红；输出确定性。

use std::fs;
use std::path::PathBuf;

use dilu_core::docs_gen::{check_tool_docs, generate_tool_docs};
use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginRegistry};
use dilu_core::tools::{ReadFileTool, Tool, WriteFileTool};
use serde_json::json;

struct MarkerTool {
    name: &'static str,
    description: &'static str,
}

impl NativePlugin for MarkerTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: self.name,
            permissions: &[],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for MarkerTool {
    fn name(&self) -> &'static str {
        self.name
    }

    fn definition(&self) -> dilu_core::ToolDefinition {
        dilu_core::ToolDefinition {
            name: self.name.to_owned(),
            description: self.description.to_owned(),
            input_schema: json!({"type": "object"}),
        }
    }

    fn execute(
        &self,
        _: &serde_json::Value,
        _: &dilu_core::tools::ToolContext<'_>,
    ) -> Result<serde_json::Value, dilu_core::tools::ToolError> {
        Ok(json!({}))
    }
}

fn write_disk(path: &PathBuf, content: &str) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)?;
    Ok(())
}

#[test]
fn generated_docs_come_from_runtime_definitions_in_sorted_order()
-> Result<(), Box<dyn std::error::Error>> {
    let mut registry = PluginRegistry::default();
    registry.register(MarkerTool {
        name: "zebra_tool",
        description: "last alphabetically",
    })?;
    registry.register(MarkerTool {
        name: "alpha_tool",
        description: "first alphabetically",
    })?;

    let docs = generate_tool_docs(&registry);

    // 运行时定义同源：名称与描述逐字出现在文档里，顺序按名称排序（确定性）。
    let alpha_pos = docs
        .find("### alpha_tool")
        .ok_or_else(|| std::io::Error::other("alpha section missing"))?;
    let zebra_pos = docs
        .find("### zebra_tool")
        .ok_or_else(|| std::io::Error::other("zebra section missing"))?;
    assert!(alpha_pos < zebra_pos, "tools sorted by name");
    assert!(docs.contains("first alphabetically"));
    assert!(docs.contains("last alphabetically"));
    // 头注：声明生成器产物、勿手改。
    assert!(docs.contains("generated"));
    Ok(())
}

#[test]
fn generation_is_deterministic_regardless_of_registration_order()
-> Result<(), Box<dyn std::error::Error>> {
    let build = |reversed: bool| -> Result<PluginRegistry, Box<dyn std::error::Error>> {
        let mut registry = PluginRegistry::default();
        let tools: Vec<MarkerTool> = vec![
            MarkerTool {
                name: "read_file",
                description: "reads a workspace file",
            },
            MarkerTool {
                name: "write_file",
                description: "writes a workspace file",
            },
            MarkerTool {
                name: "bash",
                description: "runs a shell command",
            },
        ];
        if reversed {
            for tool in tools.into_iter().rev() {
                registry.register(tool)?;
            }
        } else {
            for tool in tools {
                registry.register(tool)?;
            }
        }
        Ok(registry)
    };

    let forward = generate_tool_docs(&build(false)?);
    let reversed = generate_tool_docs(&build(true)?);
    assert_eq!(forward, reversed, "byte-identical regardless of order");
    Ok(())
}

#[test]
fn check_passes_when_disk_matches_and_fails_naming_drifted_tool()
-> Result<(), Box<dyn std::error::Error>> {
    let mut registry = PluginRegistry::default();
    registry.register(ReadFileTool)?;
    registry.register(WriteFileTool)?;
    let docs = generate_tool_docs(&registry);

    let directory = std::env::temp_dir().join(format!(
        "dilu-docs-gen-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    let disk_path = directory.join("tools.md");
    write_disk(&disk_path, &docs)?;
    let on_disk = fs::read_to_string(&disk_path)?;
    check_tool_docs(&registry, &on_disk).map_err(|e| std::io::Error::other(e.to_string()))?;

    // 漂移注入（红）：篡改 write_file 描述一行 → check 红，报工具名。
    let tampered = docs.replace("write", "overwrite");
    assert_ne!(tampered, docs);
    let error = check_tool_docs(&registry, &tampered)
        .err()
        .ok_or_else(|| std::io::Error::other("tampered docs must fail check"))?;
    assert!(
        error.to_string().contains("write_file"),
        "drift error names the tool: {error}"
    );

    // 正文漂移（节头不动）也是漂移：只改描述文本 → 红，报对工具名。
    let body_only = docs.replace(
        "Read a UTF-8 file in the selected workspace and return line hashes for safe edits.",
        "Read any file.",
    );
    assert_ne!(body_only, docs);
    let error = check_tool_docs(&registry, &body_only)
        .err()
        .ok_or_else(|| std::io::Error::other("body drift must fail check"))?;
    assert!(
        error.to_string().contains("read_file"),
        "body drift error names the tool: {error}"
    );

    // 缺失条目也是漂移：磁盘文档少一个工具节 → 红。
    let truncated = docs.split("### write_file").next().unwrap_or("").to_owned();
    let error = check_tool_docs(&registry, &truncated)
        .err()
        .ok_or_else(|| std::io::Error::other("missing section must fail check"))?;
    assert!(error.to_string().contains("write_file"), "{error}");

    let _ = fs::remove_dir_all(&directory);
    Ok(())
}
