// One arena in a Vec, nodes named by index (0 is no node): freeing a tree is one truncate.
#[derive(Clone, Copy)]
struct Node { l: u32, r: u32 }
fn make(a: &mut Vec<Node>, d: i64) -> u32 {
    if d == 0 { return 0; }
    let l = make(a, d - 1);
    let r = make(a, d - 1);
    a.push(Node { l, r });
    (a.len() - 1) as u32
}
fn check(a: &[Node], t: u32) -> i64 { if t == 0 { 0 } else { let n = a[t as usize]; 1 + check(a, n.l) + check(a, n.r) } }
fn main() {
    let mut a = Vec::with_capacity(1 << 20);
    let mut total = 0;
    for _ in 0..20 {
        a.clear();
        a.push(Node { l: 0, r: 0 });
        let t = make(&mut a, 16);
        total += check(&a, t);
    }
    println!("{}", total);
}
