//! PLAN-983 r25/F-R5 持久回归：模块级泛型静态初始化帧不变量。
//!
//! 根因：0 局部帧不发射 RESERVE_STACK（native 参数边界算式假设 +1 惯例
//! 槽）+ 依赖模块顶层无包装帧头 ⇒ 模块级 `List<T>.new([..])` 的首个实参
//! 帧被 shim 误判无参、静默得空表。修复=恒发射 reserve + 依赖模块镜像
//! script wrapper 帧头（lang `301b39b61`）。本文件固定八变体（含无参
//! 负控）。具名边界（独立缺陷、另记）：`String.new` 的 shim 无条件弹
//! 2 参且参数序与源序不匹配。
use auto_lang_core::run_autovm_capture;

fn run(tag: &str, src: &str, want: &str) {
    let out = run_autovm_capture(src);
    let ok = matches!(&out, Ok((st, so)) if st == "0" && so.trim() == want);
    eprintln!(
        "{tag}: {:?} want={want} {}",
        out,
        if ok { "OK" } else { "MISMATCH" }
    );
    assert!(ok, "{tag}: {out:?} want {want}");
}

#[test]
fn p983_f_r5_all_variants() {
    run(
        "A1 module List<Item>.new",
        r#"
type Item { id int, name str }
var items List<Item> = List<Item>.new([
    Item { id: 1, name: "one" },
    Item { id: 2, name: "two" },
])
fn main() int {
    print(items.len())
    return 0
}
"#,
        "2",
    );
    run(
        "A2 module List<int>.new",
        r#"
var xs List<int> = List<int>.new([1, 2, 3])
fn main() int {
    print(xs.len())
    return 0
}
"#,
        "3",
    );
    // 具名边界（非 F-R5 机制，样例不涉、另记）：String.new 的 shim
    // 无条件弹 2 参且参数序有既有怪癖——无参形态空栈 underflow panic、
    // 两参形态顺序与源序不匹配；独立缺陷，不并入 F-R5 验收。

    run(
        "A5 module List<Item> empty-new",
        r#"
type Item { id int, name str }
var items List<Item> = List<Item>.new([])
fn main() int {
    print(items.len())
    return 0
}
"#,
        "0",
    );
    run(
        "B3 module init main reads",
        r#"
var xs List<int> = List<int>.new([1, 2, 3])
fn main() int {
    print(xs.len())
    return 0
}
"#,
        "3",
    );
    run(
        "B2 helper fn reads global",
        r#"
var xs List<int> = List<int>.new([1, 2, 3])
fn get_len() int {
    return xs.len()
}
fn main() int {
    print(get_len())
    return 0
}
"#,
        "3",
    );
    run(
        "C plain array still works",
        r#"
type Item { id int, name str }
var items []Item = [
    Item { id: 1, name: "one" },
    Item { id: 2, name: "two" },
]
fn main() int {
    print(items.len())
    return 0
}
"#,
        "2",
    );
    run(
        "D fn-call init still works",
        r#"
fn mk() int { return 7 }
var seeded int = mk()
fn main() int {
    print(seeded)
    return 0
}
"#,
        "7",
    );
    run(
        "E no-arg List.new stays empty",
        r#"
var xs List<int> = List<int>.new()
fn main() int {
    print(xs.len())
    return 0
}
"#,
        "0",
    );
}
