//! A project that runs right away with `evpkg dev`.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::{Args, Res, pack, write};

const HTML: &str = include_str!("../templates/index.html");
const JS: &str = include_str!("../templates/main.js");
const TS: &str = include_str!("../templates/main.ts");
const PLUGIN: &str = include_str!("../templates/plugin.rs");
const PROGRAM: &str = include_str!("../templates/run.sh");
const PREPARE: &str = include_str!("../templates/prepare.sh");
const PLUGIN_SDK: &str = include_str!("../../../sdk/rust/src/evuios.rs");
/// Types of the SDK, which the car itself provides.
const TYPES: &[(&str, &str)] = &[
    ("index.d.ts", include_str!("../../../sdk/web/dist/index.d.ts")),
    ("api.gen.d.ts", include_str!("../../../sdk/web/dist/api.gen.d.ts")),
    ("client.d.ts", include_str!("../../../sdk/web/dist/client.d.ts")),
    ("camera.d.ts", include_str!("../../../sdk/web/dist/camera.d.ts")),
];

pub fn run(a: &Args) -> Res {
    let id = a.plain.first().ok_or("请写明应用标识，例如 community.trip-note")?;
    if !evpkg_spec::is_valid_app_id(id) {
        return Err(format!("{id} 不能作为应用标识。应为“发布者.应用名”，只用小写字母、数字和连字符"));
    }
    if evpkg_spec::is_official_name(id) {
        eprintln!("提示：evui. 开头的名字留给官方应用，没有官方密钥时无法安装");
    }
    let short = id.split('.').next_back().unwrap_or(id);
    let dir = PathBuf::from(a.plain.get(1).map_or(short, String::as_str));
    if dir.join("evpkg.json").exists() {
        return Err(format!("{} 里已经有工程", dir.display()));
    }
    let with: Vec<&str> = a.get("with").unwrap_or("ui").split(',').map(str::trim).collect();
    if let Some(bad) = with.iter().find(|w| !["ui", "plugin", "native", "module", "automation", "theme"].contains(w)) {
        return Err(format!("--with 不认识 {bad}，可选 ui、plugin、native、module、automation、theme"));
    }
    let has = |w: &str| with.contains(&w);
    let fill = |s: &str| s.replace("__NAME__", short);
    let mut m = json!({
        "schema": evpkg_spec::MANIFEST_SCHEMA, "app_id": id, "version": "0.1.0", "name": short, "author": "", "summary": "一句话说明这个应用做什么",
        "category": "工具", "platform": {"api": evpkg_spec::API_LEVEL}
    });
    let mut caps: Vec<Value> = Vec::new();
    if has("ui") || has("plugin") {
        caps.push(json!({"cap": "vehicle.state", "reason": "显示电量"}));
    }
    if has("ui") || has("automation") {
        caps.push(json!({"cap": "notify", "reason": "显示提醒"}));
    }
    if has("ui") {
        m["ui"] = json!({"entry": "index.html", "spa": false});
        let ts = a.has("ts");
        let page = fill(HTML);
        if ts {
            write(&dir.join("src/index.html"), page)?;
            write(&dir.join("src/main.ts"), fill(TS))?;
            write(&dir.join("src/evuios.d.ts"), "import type { Evuios } from './evuios/index';\ndeclare global { const evuios: Evuios }\n")?;
            for (n, t) in TYPES {
                write(&dir.join("src/evuios").join(n), t)?;
            }
            let build = "tsc --noEmit && esbuild src/main.ts --bundle --format=esm --target=chrome120 --charset=utf8 --outfile=http/main.js && cp src/index.html http/";
            let pkg = json!({"name": short, "private": true, "type": "module", "scripts": {"build": build}, "devDependencies": {"esbuild": "0.25.12", "typescript": "5.9.3"}});
            write(&dir.join("package.json"), serde_json::to_vec_pretty(&pkg).unwrap_or_default())?;
            let conf = json!({"compilerOptions": {"target": "ES2022", "module": "ESNext", "moduleResolution": "bundler", "lib": ["ES2022", "DOM"], "strict": true, "skipLibCheck": true}, "include": ["src"]});
            write(&dir.join("tsconfig.json"), serde_json::to_vec_pretty(&conf).unwrap_or_default())?;
        } else {
            write(&dir.join("http/index.html"), page)?;
            write(&dir.join("http/main.js"), fill(JS))?;
        }
    }
    if has("plugin") {
        m["plugin"] = json!({"module": "plugin.wasm", "events": ["vehicle.state.changed"]});
        let cargo = format!(
            "[package]\nname = \"{short}-plugin\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n[dependencies]\n\
             serde = {{ version = \"1\", features = [\"derive\"] }}\nserde_json = \"1\"\n\n[profile.release]\nopt-level = \"s\"\nlto = true\npanic = \"abort\"\nstrip = true\n\n[workspace]\n"
        );
        write(&dir.join("plugin/Cargo.toml"), cargo)?;
        write(&dir.join("plugin/src/lib.rs"), PLUGIN)?;
        write(&dir.join("plugin/src/evuios.rs"), PLUGIN_SDK)?;
    }
    if has("native") {
        m["native"] = json!({"service": "native/run.sh"});
        write(&dir.join("native/run.sh"), PROGRAM)?;
    }
    if has("module") {
        m["module"] = json!({"prepare": "module/prepare"});
        caps.push(json!({"cap": "root", "reason": "在车机的 /etc/hosts 里加一行"}));
        write(&dir.join("module/prepare"), fill(PREPARE))?;
    }
    if has("automation") {
        m["automations"] = json!([{"id": "low-battery", "title": "停车后电量低时提醒", "on": {"signal": "vehicle.gear", "becomes": "park"},
            "if": [{"signal": "vehicle.soc", "lt": 30}], "do": [{"call": "notify.show", "params": {"text": "电量不足 30%，记得充电", "level": "warning"}}]}]);
    }
    if has("theme") {
        m["theme"] = json!({"is_light": false, "bg": "#10151c", "surface": "#161d26", "card": "#1c2530", "card_active": "#273342", "border": "rgba(255, 255, 255, 0.08)",
            "text": "#eef3f8", "muted": "#93a1b2", "primary": "#3aa0ff", "radius_card": "16px", "radius_btn": "12px"});
    }
    if !caps.is_empty() {
        m["permissions"] = json!({"required": caps});
    }
    m["store"] = json!({"description": "", "changelog": "第一个版本"});
    write(&dir.join("evpkg.json"), serde_json::to_vec_pretty(&m).unwrap_or_default())?;
    write(&dir.join(".gitignore"), "node_modules/\ntarget/\ndist/\n.evpkg-dev/\n*.secret\n")?;
    pack::manifest(&dir)?;
    println!("已创建 {}\n下一步：cd {} && evpkg dev --open", dir.display(), dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_project_passes_the_check() {
        let dir = std::env::temp_dir().join(format!("evpkg-new-{}", std::process::id()));
        for with in ["ui", "ui,native", "native", "module", "native,module", "automation", "theme"] {
            let _ = std::fs::remove_dir_all(&dir);
            run(&Args::parse(["community.hello", dir.to_str().unwrap(), "--with", with].map(str::to_owned).to_vec()).unwrap()).unwrap();
            pack::check_dir(&dir, None).unwrap_or_else(|e| panic!("{with}: {e}"));
        }
        // A plugin would have to be compiled first.
        let _ = std::fs::remove_dir_all(&dir);
        run(&Args::parse(["community.hello", dir.to_str().unwrap(), "--with", "ui,plugin,native"].map(str::to_owned).to_vec()).unwrap()).unwrap();
        assert_eq!(pack::plugin_source(&dir), Some(dir.join("plugin")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
