#!/usr/bin/env bash
# P3-MCP-06: the Claude Code smoke test. Claude Code registers `duscope mcp`
# with the command its documentation gives for a local stdio server
# (https://code.claude.com/docs/en/mcp, "Add a local stdio server"; the
# default scope, local, keyed to the working directory), then makes the
# three tool calls in print mode, with those three tools allowed and no
# other. Reads ANTHROPIC_API_KEY. See common.sh for the options and the log.
#
# Its last leg checks that Claude Code loads the skill duscope writes
# (P3-AGT-02): `duscope agent --skill` writes it to the temporary home, where
# no earlier leg has it, and one more short prompt starts the client, whose
# output lists the skills it loaded: the script fails unless duscope is one.
# A dry run writes the skill and plays no client here.

# The version the smoke test installs (npm @anthropic-ai/claude-code); a
# change of it is a change to this file.
CLAUDE_CODE_VERSION=2.1.319

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source-path=SCRIPTDIR source=common.sh
. "$here/common.sh"

smoke_init "Claude Code" claude-code "$@"
need_key ANTHROPIC_API_KEY
install_client @anthropic-ai/claude-code "$CLAUDE_CODE_VERSION" claude

section "Registration"
step claude mcp add --transport stdio duscope -- duscope mcp --roots "$TREE" ||
    fail "claude mcp add failed"
step claude mcp list || fail "claude mcp list failed"

section "Prompt"
printf '%s\n' "$PROMPT" >>"$LOG"

allowed=mcp__duscope__duscope_scan,mcp__duscope__duscope_top,mcp__duscope__duscope_summary
ask claude -p "$PROMPT" --output-format json --max-turns 10 --allowedTools "$allowed" ||
    fail "claude -p failed"
# The JSON result holds the final answer and the usage, not the tools'
# results: an answer naming the directory shows the client read them.
((DRY_RUN)) || cp "$CLIENT_OUT" "$ANSWER"

# The delete phase: the same server with --allow-delete, its one extra tool
# not allowed, so print mode is expected not to grant it, and the output's
# permission_denials to record the prompt left unanswered (unobserved until
# the first real run).
section "Delete registration"
step claude mcp add --transport stdio duscope-delete -- duscope mcp --roots "$TREE" --allow-delete ||
    fail "claude mcp add failed"
ask_delete claude -p "$DELETE_PROMPT" --output-format json --max-turns 6 \
    --allowedTools mcp__duscope-delete__duscope_explain
verify_delete

# The second leg: duscope_delete allowed too, so that print mode runs it
# unless Claude Code asks for the person the tool demands
# (`_meta["anthropic/requiresUserInteraction"]`). Whether it asked, refused
# or ran the tool shows in its output and in whether the file moved; recorded,
# not judged (unobserved until the first real run).
ask_delete_allowed claude -p "$DELETE_ALLOWED_PROMPT" --output-format json --max-turns 6 \
    --allowedTools mcp__duscope-delete__duscope_explain,mcp__duscope-delete__duscope_delete
verify_delete_allowed

# The skill. The `init` line of the stream-json output, which print mode gives
# only with --verbose, lists by name the skills the client loaded. What the
# client answers, and its exit status, are not judged.
section "Skill"
printf '$ %s\n' "$(shown duscope agent --skill --dir "$HOME")" >>"$LOG"
duscope agent --skill --dir "$HOME" >>"$LOG" 2>&1 || fail "duscope agent --skill failed"
[[ -f $HOME/.claude/skills/duscope/SKILL.md ]] ||
    fail "duscope agent --skill wrote no $HOME/.claude/skills/duscope/SKILL.md"

section "Skill client"
skill_ask=(claude -p "Answer with the word ok." --max-turns 1 --output-format stream-json --verbose)
printf '$ %s\n' "$(shown "${skill_ask[@]}")" >>"$LOG"
if ((DRY_RUN)); then
    printf '(the dry run plays no client here: only a client can list the skills it loads)\n' >>"$LOG"
else
    skill_out=$WORK/skill.jsonl
    "${skill_ask[@]}" >"$skill_out" 2>>"$LOG" || true
    cat "$skill_out" >>"$LOG"
    jq -enR 'first(inputs | fromjson? | objects | select(.type == "system" and .subtype == "init"))
        | .skills | arrays | index("duscope") != null' "$skill_out" >/dev/null 2>>"$LOG" ||
        fail "Claude Code lists no skill named duscope"
    printf '\nSkill: Claude Code lists the skill duscope wrote\n' >>"$LOG"
fi
verify
