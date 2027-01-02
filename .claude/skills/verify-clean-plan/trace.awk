# Turns TLC's counterexample into one line per step, in the model's words:
# who moved (clean, or the other program), the label it ran, and what the
# step changed: entries added (+folder/name=object) and taken away
# (-folder/name=object), mounts, and clean's answer and record.
#
#   awk -f trace.awk <TLC output>
#
# POSIX awk only (macOS's awk, gawk, mawk, busybox): no gawk extensions.

# out[t] = 1 for each "folder/name=object" in a links value; returns the count.
function entries(s, out,    n, m, a) {
    split("", out); n = 0
    while (match(s, /<<"[^"]*", "[^"]*", "[^"]*">>/)) {
        m = substr(s, RSTART + 3, RLENGTH - 6)
        split(m, a, /", "/)
        out[a[1] "/" a[2] "=" a[3]] = 1; n++
        s = substr(s, RSTART + RLENGTH)
    }
    return n
}

# "MR on D", and how the read of the mount table did not see it, for each
# mount in a mounts value. TLC puts a space inside the brackets of a record
# it writes over several lines.
function mountlist(s,    r, m, at, root, late) {
    r = ""
    while (match(s, /\[ ?at [|]-> "[^"]*", root [|]-> "[^"]*"[^]]*late [|]-> (TRUE|FALSE), missed [|]-> (TRUE|FALSE) ?\]/)) {
        m = substr(s, RSTART, RLENGTH)
        at = m; sub(/^\[ ?at [|]-> "/, "", at); sub(/".*/, "", at)
        root = m; sub(/.*root [|]-> "/, "", root); sub(/".*/, "", root)
        late = (m ~ /late [|]-> TRUE/) ? " (after the table read)" : ""
        if (m ~ /missed [|]-> TRUE/) late = " (missed by the table read)"
        r = r (r == "" ? "" : ", ") root " on " at late
        s = substr(s, RSTART + RLENGTH)
    }
    return "{" r "}"
}

# Prints the state just read, against the one before it.
function flush(    n, lab, who, out, k, i, v, cur) {
    if (head == "") return
    n = head; sub(/^State /, "", n); sub(/:.*/, "", n)
    if (head ~ /Initial predicate/) lab = "init"
    else if (match(head, /<[A-Za-z_0-9]+ line/)) lab = substr(head, RSTART + 1, RLENGTH - 6)
    else { lab = head; sub(/^State [0-9]+: */, "", lab) }
    who = (lab == "init") ? "" : (lab == "A_step") ? "other" : "clean"
    out = ""
    if (!("links" in val)) {   # TLC lists no variables for a stuttering step
        printf "%5s  %-6s %-14s%s\n", n, "", lab, "  nothing moves again"
        head = ""; steps++; return
    }
    entries(val["links"], cur)
    if (steps > 0) {
        for (k in cur) if (!(k in old)) out = out "  +" k
        for (k in old) if (!(k in cur)) out = out "  -" k
        for (i = 1; i <= nwatch; i++) {
            k = watch[i]
            if (!(k in val) || val[k] == prev[k]) continue
            v = val[k]
            if (k == "mounts" || k == "mountsMoved") v = mountlist(v)
            out = out "  " k " = " v
        }
    }
    printf "%5s  %-6s %-14s%s\n", n, who, lab, out
    split("", old); for (k in cur) old[k] = 1
    split("", prev); for (k in val) prev[k] = val[k]
    split("", val)
    steps++
    head = ""
}

BEGIN {
    nwatch = split("plan mounts outcome removed topRemoved trashed mountsMoved npath path moved across wayLink fbExcused", watch, " ")
    steps = 0; head = ""; intrace = 0; last = ""
}

/^Error:/ && !intrace { print; next }
/^State [0-9]+:/ || /^Back to state/ {
    flush()
    if (!intrace) { intrace = 1; print ""; print "Step  Who    Label         What the step changed" }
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
    if (steps > 0) print "At the end: outcome " prev["outcome"] "; clean at " prev["pc"]
}
