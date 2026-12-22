# Writes a differential test: every pattern through `@regex` and through `std.regex` (the reference).
pats=[
 # (pattern, groups, alphabet)
 (r"a|ab", [], "ab "), (r"(?<g>ab|a)(?<h>b*)", ["g","h"], "abc"), (r"a+?b", [], "aab "),
 (r"a.*?c", [], "abc\n"), (r"a.*c|a", [], "abc"), (r"(?<g>a*)(?<h>a?)b", ["g","h"], "aab "),
 (r"^ab+", [], "ab\n"), (r"ab+$", [], "ab\n"), (r"(?m)^(?<g>a+)$", ["g"], "ab\n"),
 (r"\bfoo\b", [], "fo ,"), (r"\Bo+\b", [], "fo ,"), (r"\Aa|b\z", [], "ab"),
 (r"(?i)abc(?<g>d)?", ["g"], "aAbBcCdD"), (r"(?<k>[a-z]+)=(?<v>[0-9]*);?", ["k","v"], "ab=12; "),
 (r"(?<g>\d{1,3})\.(?<h>\d+)", ["g","h"], "012. x"), (r"x(?<g>a|b)*y", ["g"], "abxy"),
 (r"x(?:(?<g>a)|(?<h>b))+y", ["g","h"], "abxy"), (r"[^ab]+c", [], "abcde\n"),
 (r"(?<g>a|b)c|(?<h>a)d", ["g","h"], "abcd"), (r"(?<g>.+?)(?<h>,|;)", ["g","h"], "ab,; "),
 (r"(?<g>\w+)@(?<h>\w+)\.com", ["g","h"], "ab@.com "), (r"(?s)a.b", [], "ab\n"),
 (r"(?<g>a{2,4})(?<h>a{1,2})", ["g","h"], "aaaab"), (r"(?u)é+(?<g>.)", ["g"], "éeà x"),
 (r"(?<g1>a)(?<g2>b)(?<g3>c)(?<g4>d)(?<g5>a)(?<g6>b)(?<g7>c)(?<g8>d)", ["g%d"%i for i in range(1,9)], "abcd"),
 # Matches of bounded length: found through the window filter.
 (r"agggtaaa|tttaccct|[cgt]gggtaaa|tttaccc[acg]", [], ["a","c","g","t","agggt","aaa","tttac","cct"]),
 (r"(?<g>ab{1,3})ab(?<h>c?)", ["g","h"], ["a","b","c","abbab","ab"]),
 (r"\bhello\b", [], ["hello","h","e"," ","lo"]), (r"(?m)^abcde$", [], ["abcde","ab","\n","cde"]),
 (r"abcab|cabca", [], ["a","b","c","abc","cab"]),
 # More states than the run-time automaton keeps: the simulation takes over.
 (r"(?:a|b)*a(?:a|b){9}c", [], ["a","b","ab","ba","c","aaaa","bbab"]),
]
def lit(s):
    return '"'+s.replace('\\','\\\\').replace('"','\\"').replace('#','\\#').replace('\n','\\n')+'"'
# One program for each group of eight patterns: the optimiser is slow on one very large program.
every=pats
for part in range((len(every)+7)//8):
    pats=every[8*part:8*part+8]
    out=["/// `@regex`, `std.regex` and its backtracking search agree on random texts. Written by `gen_regex_dfa.py`: do not edit.","","import std.regex",""]
    for i,(p,gs,_) in enumerate(pats):
        names=["all"]+gs
        body="(?<all>%s)"%p
        if p.startswith("(?"):
            j=p.index(")")
            if p[2:j].isalpha(): body=p[:j+1]+"(?<all>%s)"%p[j+1:]
        pats[i]=(body,gs,pats[i][2])
        opt={"x(?<g>a|b)*y":["g"],r"x(?:(?<g>a)|(?<h>b))+y":["g","h"],r"(?i)abc(?<g>d)?":["g"],r"(?<g>a|b)c|(?<h>a)d":["g","h"]}.get(p,[])
        out+=["@regex(%s)"%lit(body),"struct p%d {"%i,"    all: string"]+["    %s: string%s"%(g,"?" if g in opt else "") for g in gs]+["}",""]
        fields=['m.all']+[("(copy m.%s ?? \"\")"%g if g in opt else "m.%s"%g) for g in gs]
        out+=["fn check%d(text: str) -> int ! parse_error {"%i,
         "    const re = regex.compile(%s)?"%lit(body),
         "    const want = re.searchAll(text, 10000000) ?? []","    const fast = re.findAll(text)","    const got = p%dFindAll(text)"%i,
         "    var bad = 0","    if want.len() != got.len() || p%dIsMatch(text) != (want.len() > 0) { bad += 1 }"%i,
         "    if fast.len() != want.len() || re.isMatch(text) != (want.len() > 0) { bad += 1 }",
         "    var j = 0","    while j < fast.len() && j < want.len() {","        if fast[j].start != want[j].start || fast[j].end != want[j].end { bad += 1 }","        j += 1","    }",
         "    var i = 0","    while i < want.len() && i < got.len() {","        const w = copy want[i]","        const m = copy got[i]"]
        for n,g in enumerate(names):
            out.append("        if (w.named(re, text, \"%s\") ?? \"\") != %s { bad += 1 }"%(g,fields[n]))
        out+=["        i += 1","    }","    ok(bad)","}",""]
    out+=["fn text(alphabet: [string], inout seed: int) -> string {","    var t = \"\"","    seed = (seed * 1103515245 + 12345) % 2147483648",
     "    const len = (seed / 65536) % 24","    for _ in 0..len {","        seed = (seed * 1103515245 + 12345) % 2147483648",
     "        t.pushStr!(alphabet[(seed / 65536) % alphabet.len()])","    }","    t","}",""]
    # One function for each pattern, so that `main` stays small for the optimiser.
    for i,(_,_,a) in enumerate(pats):
        out+=["fn run%d(inout seed: int) -> void ! parse_error {"%i,"    const alphabet: [string] = [%s]"%", ".join(lit(c) for c in a),"    var bad = 0",
              "    for _ in 0..8 {","        const t = text(alphabet, seed!)","        bad += check%d(t)?"%i,"    }",
              "    print(%d, bad)"%i,"}",""]
    out+=["fn main() -> void ! parse_error {","    var seed = 7"]
    out+=["    run%d(seed!)?"%i for i in range(len(pats))]
    out.append("}")
    open("compiler/std/tests/regex_dfa_%d.pel"%part,"w").write("\n".join(out)+"\n")
    open("compiler/std/tests/regex_dfa_%d.out"%part,"w").write("".join("%d 0\n"%i for i in range(len(pats))))
