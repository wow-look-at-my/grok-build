#!/usr/bin/env bash
# no-recursive-grep-guard.sh — PreToolUse hook that blocks recursive grep.

SHELLS=(sh bash dash zsh ash ksh mksh)
# The real command can follow the flags and arguments of a wrapper.
WRAPPERS=(sudo doas command env time nice nohup stdbuf exec xargs setsid)
GREPS=(grep egrep fgrep)
# grep options that take the next token as their value.
ARG_OPTS=(-e -f -m -A -B -C -D)
MAX_DEPTH=5

DENY_REASON="Blocked: recursive grep (grep -r/-R/--recursive/rgrep) can read an entire \
directory tree into memory and OOM-kill the agent process on large repos. Use the \
dedicated search tool instead, which streams ripgrep results safely."

# is_in WORD LIST...: true when WORD is one of LIST.
is_in() {
	local word=$1 item
	shift
	for item in "$@"; do
		[[ $item == "$word" ]] && return 0
	done
	return 1
}

# Read the body of $(...) in $1. $2 is the index of the "$". A ")" inside a
# quoted string does not close it. Sets R_NEXT (the index after the ")") and
# R_BODY.
read_paren_subst() {
	local s=$1 n=${#1} i=$(($2 + 2)) depth=1 quote='' c start
	start=$i
	while ((i < n && depth > 0)); do
		c=${s:i:1}
		if [[ -n $quote ]]; then
			[[ $c == "$quote" ]] && quote=''
		elif [[ $c == "'" || $c == '"' ]]; then
			quote=$c
		elif [[ $c == '(' ]]; then
			depth=$((depth + 1))
		elif [[ $c == ')' ]]; then
			depth=$((depth - 1))
			((depth == 0)) && break
		fi
		i=$((i + 1))
	done
	R_NEXT=$((i + 1))
	R_BODY=${s:start:i-start}
}

# Read the body of a backtick substitution in $1. $2 is the index of the
# first backtick. Sets R_NEXT and R_BODY.
read_backtick_subst() {
	local s=$1 n=${#1} i=$(($2 + 1)) start
	start=$i
	while ((i < n)) && [[ ${s:i:1} != '`' ]]; do
		i=$((i + 1))
	done
	R_NEXT=$((i + 1))
	R_BODY=${s:start:i-start}
}

# End the current token of lex. It uses the local variables of lex.
lex_flush() {
	if [[ -n $buf ]] || ((quoted)); then
		L_TEXT[${#L_TEXT[@]}]=$buf
		L_QUOTED[${#L_QUOTED[@]}]=$quoted
		L_OP[${#L_OP[@]}]=0
	fi
	buf=''
	quoted=0
}

# Lex the command string $1. Sets L_SUBST to the bodies of the live command
# substitutions.
lex() {
	local s=$1 n=${#1} i=0 c buf='' quoted=0 quote=''
	L_TEXT=()
	L_QUOTED=()
	L_OP=()
	L_SUBST=()
	while ((i < n)); do
		c=${s:i:1}
		if [[ $quote == "'" ]]; then
			if [[ $c == "'" ]]; then quote=''; else buf+=$c; fi
			i=$((i + 1))
			continue
		fi
		if [[ $quote == '"' ]]; then
			if [[ $c == '"' ]]; then
				quote=''
				i=$((i + 1))
			elif [[ $c == '$' && ${s:i+1:1} == '(' ]]; then
				read_paren_subst "$s" "$i"
				i=$R_NEXT
				L_SUBST[${#L_SUBST[@]}]=$R_BODY
			elif [[ $c == '`' ]]; then
				read_backtick_subst "$s" "$i"
				i=$R_NEXT
				L_SUBST[${#L_SUBST[@]}]=$R_BODY
			else
				buf+=$c
				i=$((i + 1))
			fi
			continue
		fi
		case $c in
		"'" | '"')
			quote=$c
			quoted=1
			i=$((i + 1))
			;;
		'#')
			# A comment runs to the end of the string.
			if [[ -z $buf ]] && ((!quoted)); then break; fi
			buf+=$c
			i=$((i + 1))
			;;
		'$')
			if [[ ${s:i+1:1} == '(' ]]; then
				read_paren_subst "$s" "$i"
				i=$R_NEXT
				L_SUBST[${#L_SUBST[@]}]=$R_BODY
			else
				buf+=$c
				i=$((i + 1))
			fi
			;;
		'`')
			read_backtick_subst "$s" "$i"
			i=$R_NEXT
			L_SUBST[${#L_SUBST[@]}]=$R_BODY
			;;
		' ' | $'\t')
			lex_flush
			i=$((i + 1))
			;;
		'|' | '&' | ';' | '(' | ')' | '{' | '}' | $'\n' | $'\r')
			lex_flush
			L_TEXT[${#L_TEXT[@]}]=$c
			L_QUOTED[${#L_QUOTED[@]}]=0
			L_OP[${#L_OP[@]}]=1
			i=$((i + 1))
			;;
		*)
			buf+=$c
			i=$((i + 1))
			;;
		esac
	done
	lex_flush
}

# True when the grep arguments request recursion. The arguments are the words
# of the segment (seg_text, seg_quoted) from index $1.
grep_args_recursive() {
	local i=$1 n=${#seg_text[@]} skip_arg=0 dir_arg=0 t
	for (( ; i < n; i++)); do
		t=${seg_text[i]}
		# The option takes this token as its value.
		if ((skip_arg)); then
			((dir_arg)) && [[ $t == recurse ]] && return 0
			skip_arg=0
			dir_arg=0
			continue
		fi
		# A quoted operand is text, never a flag.
		((seg_quoted[i])) && continue
		if [[ $t == -- ]]; then
			return 1
		elif [[ $t == -d || $t == --directories ]]; then
			skip_arg=1
			dir_arg=1
		elif [[ $t == --directories=* ]]; then
			[[ $t == *=recurse ]] && return 0
		elif is_in "$t" "${ARG_OPTS[@]}"; then
			skip_arg=1
		elif [[ $t == --recursive || $t == --dereference-recursive || $t =~ ^-[A-Za-z]*[rR] ]]; then
			return 0
		fi
	done
	return 1
}

# Inspect the -c script of a shell. The arguments are the words of the segment
# from index $1. $2 is the depth.
shell_script_recursive() {
	local i=$1 depth=$2 n=${#seg_text[@]} script=''
	# Skip the flags of the shell (-c, -lc, ...).
	while ((i < n)) && ((!seg_quoted[i])) && [[ ${seg_text[i]} == -* ]]; do
		i=$((i + 1))
	done
	for (( ; i < n; i++)); do
		script+="${script:+ }${seg_text[i]}"
	done
	[[ -n $script ]] && command_is_recursive "$script" $((depth + 1))
}

# True when the segment (seg_text, seg_quoted) runs grep recursively. $1 is
# the depth.
segment_recursive() {
	local depth=$1 idx=0 n=${#seg_text[@]} base b
	# Skip VAR=value assignments.
	while ((idx < n)) && ((!seg_quoted[idx])) && [[ ${seg_text[idx]} =~ ^[A-Za-z_][A-Za-z0-9_]*= ]]; do
		idx=$((idx + 1))
	done
	((idx >= n)) && return 1
	base=${seg_text[idx]##*/}
	# Skip a wrapper: find the next grep or shell among the words after it.
	while is_in "$base" "${WRAPPERS[@]}"; do
		idx=$((idx + 1))
		while ((idx < n)); do
			b=${seg_text[idx]##*/}
			if [[ $b == rgrep ]] || is_in "$b" "${GREPS[@]}" || is_in "$b" "${SHELLS[@]}"; then
				break
			fi
			idx=$((idx + 1))
		done
		((idx >= n)) && return 1
		base=${seg_text[idx]##*/}
	done
	if [[ $base == rgrep ]]; then
		return 0
	elif is_in "$base" "${SHELLS[@]}"; then
		shell_script_recursive $((idx + 1)) "$depth"
	elif is_in "$base" "${GREPS[@]}"; then
		grep_args_recursive $((idx + 1))
	else
		return 1
	fi
}

# command_is_recursive CMD [DEPTH]: true when the shell command runs grep
# recursively. It does no I/O.
command_is_recursive() {
	local cmd=$1 depth=${2:-0} i n
	local -a text quoted op subst seg_text seg_quoted
	((depth >= MAX_DEPTH)) && return 1
	lex "$cmd"
	# A nested call sets the L_ arrays again, so copy them.
	n=${#L_TEXT[@]}
	for ((i = 0; i < n; i++)); do
		text[i]=${L_TEXT[i]}
		quoted[i]=${L_QUOTED[i]}
		op[i]=${L_OP[i]}
	done
	for ((i = 0; i < ${#L_SUBST[@]}; i++)); do
		subst[i]=${L_SUBST[i]}
	done
	for ((i = 0; i < ${#subst[@]}; i++)); do
		command_is_recursive "${subst[i]}" $((depth + 1)) && return 0
	done
	seg_text=()
	seg_quoted=()
	for ((i = 0; i < n; i++)); do
		if ((op[i])); then
			if ((${#seg_text[@]})); then
				segment_recursive "$depth" && return 0
				seg_text=()
				seg_quoted=()
			fi
		else
			seg_text[${#seg_text[@]}]=${text[i]}
			seg_quoted[${#seg_quoted[@]}]=${quoted[i]}
		fi
	done
	((${#seg_text[@]})) && segment_recursive "$depth" && return 0
	return 1
}

# check WANT CMD: one --self-test case. WANT is deny or allow.
check() {
	local want=$1 cmd=$2 got=allow
	command_is_recursive "$cmd" && got=deny
	TOTAL=$((TOTAL + 1))
	if [[ $got != "$want" ]]; then
		FAILURES=$((FAILURES + 1))
		printf 'FAIL: %s -> %s (want %s)\n' "$cmd" "$got" "$want"
	fi
}

# Keep these cases in sync with the README.
# shellcheck disable=SC2016
self_test() {
	TOTAL=0
	FAILURES=0
	check deny 'grep -r foo .'
	check deny 'grep -R foo .'
	check deny 'grep --recursive foo .'
	check deny 'grep -rn TODO src'
	check deny 'rgrep foo .'
	check deny '/usr/bin/grep -r x'
	check deny 'egrep -r x .'
	check deny 'FOO=bar grep -r x'
	check deny 'cat x | grep -r y'
	check deny 'sudo grep -r x'
	check deny 'sudo -u root grep -r x'
	check deny 'xargs -0 grep -r .'
	check deny 'nice -n 10 grep -r x'
	check deny 'grep -d recurse x'
	check deny 'grep -d "recurse" x'
	check deny 'grep --directories=recurse x'
	check deny 'grep --include="*.rs" -r .'
	check deny 'grep -e "p" -r .'
	check deny 'bash -c "grep -r x"'
	check deny 'bash -c grep -r x'
	check deny 'echo "$(grep -r x)"'
	check deny 'foo=$(grep -r x)'
	check deny 'cat <(grep -r x)'
	check deny '{ grep -r x; }'
	check deny 'grep -r x . # note'
	check deny 'echo `grep -r x`'
	check allow 'grep foo file'
	check allow 'grep -n foo file'
	check allow 'ls -R | grep foo'
	check allow 'grep -e -r file'
	check allow 'grep -- -r file'
	check allow 'grep -A 3 foo file'
	check allow 'grep -d skip foo file'
	check allow 'grep "rm -rf" log'
	check allow 'grep "-r" file'
	check allow 'grep --include="*.rs" foo file'
	check allow 'grep foo file # uses -r'
	check allow "echo '\$(grep -r x)'"
	check allow 'echo "$(ls)"'
	check allow 'sudo ls -R'
	check allow 'echo grep -r as text'
	check allow 'xargs grep foo'
	check allow '{ echo hi; }'
	check allow ''
	printf '%d/%d passed\n' $((TOTAL - FAILURES)) "$TOTAL"
	((FAILURES == 0))
}

main() {
	local arg command
	for arg in "$@"; do
		if [[ $arg == --self-test ]]; then
			self_test
			exit $?
		fi
	done
	if ! command -v jq >/dev/null 2>&1; then
		echo "no-recursive-grep-guard: jq is not installed, so no command was checked" >&2
		exit 1
	fi
	# Both the camelCase and the snake_case envelope are accepted.
	command=$(jq -r '
		(if type == "object" then (.toolInput // .tool_input) else empty end)
		| (if type == "object" then .command else empty end)
		| (if type == "string" then . else empty end)
	' 2>/dev/null)
	if [[ -z $command ]] || ! command_is_recursive "$command"; then
		exit 0
	fi
	# The decision is in the form this runner reads and in the Claude-style
	# hookSpecificOutput form.
	jq -cn --arg reason "$DENY_REASON" '{
		decision: "deny",
		reason: $reason,
		hookSpecificOutput: {
			hookEventName: "PreToolUse",
			permissionDecision: "deny",
			permissionDecisionReason: $reason
		}
	}'
	echo "$DENY_REASON" >&2
	exit 2
}

main "$@"
