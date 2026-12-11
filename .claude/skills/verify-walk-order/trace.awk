# Turns TLC's counterexample into one line per step, in the model's words:
# the process that moved, the label it ran, and what that step changed.
# Ends with where every process stands in the last state.
#
#   awk -f trace.awk <TLC output>
#
# POSIX awk only (macOS's awk, gawk, mawk, busybox): no gawk extensions.

# map[id] = label, from pc's "(0 :> \"W_loop\" @@ 1 :> \"M_recv\")".
function pcs(s, map,    m, k) {
    split("", map)
    while (match(s, /[0-9]+ :> "[A-Za-z_0-9]+"/)) {
        m = substr(s, RSTART, RLENGTH)
        k = m; sub(/ :>.*/, "", k)
        sub(/^[0-9]+ :> "/, "", m); sub(/"$/, "", m)
        map[k] = m
        s = substr(s, RSTART + RLENGTH)
    }
}

# out[1..n] = "entry 1", "batch 1", ..., from log's records; returns n.
function events(s, out,    n, m, d) {
    split("", out); n = 0
    while (match(s, /dir [|]-> [0-9]+, ev [|]-> "[a-z]+"/)) {
        m = substr(s, RSTART, RLENGTH)
        d = m; sub(/^dir [|]-> /, "", d); sub(/,.*/, "", d)
        sub(/.*ev [|]-> "/, "", m); sub(/"$/, "", m)
        out[++n] = m " " d
        s = substr(s, RSTART + RLENGTH)
    }
    return n
}

# The channel's messages and the deques' jobs, shortened:
# "batch 0 {1}", "batch 1 {} closes", "close 1", "finished"; "read 1", "stat 1/2.1".
function brief(s,    m) {
    gsub(/\[kind [|]-> "/, "", s)
    gsub(/", dir [|]-> /, " ", s)
    gsub(/, entries [|]-> /, " ", s)
    gsub(/, closes [|]-> FALSE\]/, "", s)
    gsub(/, closes [|]-> TRUE\]/, " closes", s)
    gsub(/, ci [|]-> 0, si [|]-> 0\]/, "", s)
    gsub(/, ci [|]-> /, "/", s)
    gsub(/, si [|]-> /, ".", s)
    gsub(/\]/, "", s)
    gsub(/ \{\}/, "", s)
    gsub(/finished 0/, "finished", s)
    while (match(s, /close [0-9]+ closes/)) {      # a close message: "close 1"
        m = substr(s, RSTART, RLENGTH); sub(/ closes$/, "", m)
        s = substr(s, 1, RSTART - 1) m substr(s, RSTART + RLENGTH)
    }
    return s
}

function role(id) { return (id in name) ? name[id] : "proc " id }

# Prints the state just read, against the one before it.
function flush(    n, i, k, moved, who, lab, out, ne, np, cand, nc, s, v) {
    if (head == "") return
    n = head; sub(/^State /, "", n); sub(/:.*/, "", n)
    if (head ~ /Initial predicate/) lab = "init"
    else if (match(head, /<[A-Za-z_0-9]+ line/)) lab = substr(head, RSTART + 1, RLENGTH - 6)
    else { lab = head; sub(/^State [0-9]+: */, "", lab) }
    if (!("pc" in val)) {   # TLC lists no variables for a stuttering step: nothing changed
        printf "%5s  %-10s %-12s%s\n", n, "(none)", lab, "  nothing moves again"
        head = ""; steps++; return
    }
    pcs(val["pc"], cur)
    who = ""
    if (steps == 0) {
        for (k in cur) {
            if (cur[k] == "M_inject") name[k] = "main"
            else if (cur[k] == "C_set") name[k] = "ctrl-c"
            else name[k] = "worker " k
        }
    } else {
        moved = ""
        for (k in cur) if (!(k in old) || cur[k] != old[k]) moved = moved (moved == "" ? "" : "|") role(k)
        if (moved == "") {   # a step that stays on its own label, as SD_push looping
            nc = 0; cand = ""
            for (k in old) if (old[k] == lab) { nc++; cand = cand (cand == "" ? "" : "|") role(k) }
            moved = (nc > 0) ? cand : "?"
        }
        who = moved
    }
    out = ""
    ne = events(val["log"], ev)
    if (steps > 0 && ne > nprev) {
        s = ""
        for (i = nprev + 1; i <= ne; i++) s = s (s == "" ? "" : ", ") ev[i]
        out = out "  sink += " s
    }
    nprev = ne
    if (steps > 0) {
        for (i = 1; i <= nwatch; i++) {
            k = watch[i]
            if (!(k in val) || val[k] == prev[k]) continue
            v = val[k]
            if (k == "chan" || k == "deque" || k == "injector") v = brief(v)
            out = out "  " k " = " v
        }
    }
    printf "%5s  %-10s %-12s%s\n", n, who, lab, out
    split("", old); for (k in cur) old[k] = cur[k]
    split("", prev); for (k in val) prev[k] = val[k]
    split("", val)
    steps++
    head = ""
}

BEGIN {
    nwatch = split("chan deque injector pending parts idle token stop cancel chanOpen finishedSent result", watch, " ")
    steps = 0; nprev = 0; head = ""; intrace = 0; last = ""
}

/^Error:/ && !intrace { print; next }
/^State [0-9]+:/ || /^Back to state/ {
    flush()
    if (!intrace) { intrace = 1; print "" ; print "Step  Process    Label       What the step changed" }
    if ($0 ~ /^Back to state/) {
        v = $0; sub(/^Back to state /, "", v); sub(/:.*/, "", v)
        print "       (from here the behaviour loops back to state " v ")"; head = ""; next
    }
    head = $0; next
}
intrace && /^\/\\ [A-Za-z_0-9]+ = / {
    last = $2
    v = $0; sub(/^\/\\ [A-Za-z_0-9]+ = /, "", v)
    val[last] = v; next
}
intrace && head != "" && /^ +[^ ]/ { v = $0; sub(/^ +/, " ", v); val[last] = val[last] v; next }
intrace && /^[0-9]+ states generated|^Finished in|^The depth|^Model checking/ { flush(); intrace = 0 }
END {
    flush()
    if (steps > 0) {
        s = ""
        for (i = 0; i < 100; i++) if ((i "") in old) s = s (s == "" ? "" : ", ") role(i "") " at " old[i ""]
        print "At the end: " s
    }
}
