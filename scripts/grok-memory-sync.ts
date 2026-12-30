#!/usr/bin/env node
// Topic sync for a grok memory store that holds its topics as Markdown files
// and has no `grok memory` fact commands.

import { createHash } from "node:crypto";
import * as fs from "node:fs";
import * as path from "node:path";
import { DatabaseSync } from "node:sqlite";

type Fact = { section: string; text: string; start: number; end: number };
type Scan = { title: string | null; facts: Fact[]; headings: { text: string; line: number }[] };
type Tombstone = {
	topic: string;
	section: string;
	statement_key: string;
	retired_at: number;
	replaced_by?: string;
};
type Stamp = { topic: string; statement_key: string; created_at: number };
type Sidecar = { version: number; tombstones: Tombstone[]; facts: Stamp[] };
type State = { tombstones: Tombstone[]; facts: Record<string, number> };

const STATE_FILE = ".grok-memory-sync.json";
const TOMBSTONES_FILE = "tombstones.json";
const CHANGE_COLUMNS = 7;

export function statementKey(statement: string): string {
	return statement.split(/\s+/u).filter(Boolean).join(" ").toLowerCase();
}

export function keyHash(statement: string): string {
	return createHash("sha256").update(statementKey(statement)).digest("hex");
}

const isFence = (line: string) => line.startsWith("```") || line.startsWith("~~~");

function headingOf(line: string): { level: number; text: string } | null {
	const match = /^(#{1,6})[ \t](.*)$/u.exec(line);
	if (!match) return null;
	const text = match[2].trim().replace(/#+$/u, "").trim();
	return text ? { level: match[1].length, text } : null;
}

function bulletOf(line: string): string | null {
	for (const marker of ["- ", "* ", "+ "]) {
		if (line.startsWith(marker)) return line.slice(marker.length).trimStart();
	}
	return null;
}

/** Reads topic Markdown into facts, each with the lines that hold it. */
export function scanTopic(text: string): Scan {
	const lines = text.split("\n");
	const scan: Scan = { title: null, facts: [], headings: [] };
	let section = "";
	let block: { start: number; end: number; parts: string[]; bullet: boolean } | null = null;
	let inFence = false;
	let leadHasText = false;
	const endBlock = () => {
		if (!block) return;
		const body = block.parts.join("\n").trimEnd();
		if (body.trim()) {
			scan.facts.push({ section, text: body, start: block.start, end: block.end });
			if (section === "" && scan.headings.length === 0) leadHasText = true;
		}
		block = null;
	};
	const push = (line: string, index: number) => {
		if (block) {
			block.parts.push(line.trimEnd());
			block.end = index + 1;
		} else {
			block = { start: index, end: index + 1, parts: [line.trimEnd()], bullet: false };
		}
	};
	lines.forEach((line, index) => {
		const fence = isFence(line.trimStart());
		if (inFence) {
			push(line, index);
			inFence = !fence;
			return;
		}
		if (fence) {
			if (!/^\s/u.test(line) && block?.bullet) endBlock();
			push(line, index);
			inFence = true;
			return;
		}
		if (!line.trim()) return endBlock();
		const heading = headingOf(line);
		if (heading) {
			endBlock();
			const isTitle =
				heading.level === 1 && scan.title === null && !leadHasText && scan.headings.length === 0;
			if (isTitle) {
				scan.title = heading.text;
				return;
			}
			section = heading.text;
			scan.headings.push({ text: heading.text, line: index });
			return;
		}
		const rest = bulletOf(line);
		if (rest !== null) {
			endBlock();
			block = { start: index, end: index + 1, parts: [rest], bullet: true };
			return;
		}
		push(line, index);
	});
	endBlock();
	// The first plain block before any heading is the summary of the topic, not a fact.
	const first = scan.facts[0];
	const isBullet = first && bulletOf(lines[first.start]) !== null;
	if (first && first.section === "" && !isBullet && !/^(```|~~~|\||>|<!--)/u.test(first.text)) {
		scan.facts.shift();
	}
	return scan;
}

function drawFact(text: string): string[] {
	const first = text.trimStart();
	if (isFence(first) || first.startsWith("|")) return text.split("\n");
	return text.split("\n").map((line, index) => {
		if (index === 0) return `- ${line}`;
		return /^\s/u.test(line) ? line : `  ${line}`;
	});
}

/** Adds one fact at the end of its section. A section that is not there is made at the end. */
export function addFact(text: string, section: string, statement: string): string {
	const lines = text.split("\n");
	const scan = scanTopic(text);
	const drawn = drawFact(statement);
	const inSection = scan.facts.filter((fact) => fact.section.toLowerCase() === section.toLowerCase());
	const heading = scan.headings.find((entry) => entry.text.toLowerCase() === section.toLowerCase());
	const last = inSection.at(-1);
	if (last) {
		lines.splice(last.end, 0, ...drawn);
	} else if (heading) {
		lines.splice(heading.line + 1, 0, ...drawn);
	} else if (section === "") {
		const at = scan.headings[0]?.line ?? lines.length;
		lines.splice(at, 0, ...drawn, "");
	} else {
		while (lines.length > 0 && lines.at(-1) === "") lines.pop();
		lines.push("", `## ${section}`, ...drawn, "");
	}
	return lines.join("\n");
}

/** Takes the lines of one fact out of the topic. */
export function removeFact(text: string, hash: string): string {
	const fact = scanTopic(text).facts.find((entry) => keyHash(entry.text) === hash);
	if (!fact) return text;
	const lines = text.split("\n");
	lines.splice(fact.start, fact.end - fact.start);
	return lines.join("\n");
}

function readJson<T>(file: string, fallback: T): T {
	if (!fs.existsSync(file)) return fallback;
	return JSON.parse(fs.readFileSync(file, "utf8")) as T;
}

function writeAtomic(file: string, text: string): void {
	fs.mkdirSync(path.dirname(file), { recursive: true });
	const temp = `${file}.${process.pid}.tmp`;
	fs.writeFileSync(temp, text);
	fs.renameSync(temp, file);
}

function openState(scopeDir: string): DatabaseSync {
	const file = path.join(scopeDir, "memory_state.sqlite");
	if (!fs.existsSync(file)) throw new Error(`${scopeDir} holds no memory_state.sqlite`);
	const db = new DatabaseSync(file);
	db.exec("PRAGMA busy_timeout = 10000");
	return db;
}

function tableColumns(db: DatabaseSync, table: string): string[] {
	return db
		.prepare(`PRAGMA table_info(${table})`)
		.all()
		.map((row) => String((row as { name: unknown }).name));
}

/** The topic paths that the store forgot or set aside. */
function excludedPaths(db: DatabaseSync): Set<string> {
	const paths = new Set<string>();
	for (const table of ["memory_v2_tombstones", "memory_v2_quarantined_paths"]) {
		if (!tableColumns(db, table).includes("relative_path")) continue;
		for (const row of db.prepare(`SELECT relative_path FROM ${table}`).all()) {
			paths.add(String((row as { relative_path: unknown }).relative_path));
		}
	}
	return paths;
}

/** Records one topic write in the change log of the store, in one transaction. */
function recordChange(db: DatabaseSync, relative: string, content: string, now: number): void {
	const columns = tableColumns(db, "memory_v2_changes");
	if (columns.length !== CHANGE_COLUMNS) {
		throw new Error(
			`memory_v2_changes has the columns [${columns.join(", ")}], and this tool writes ${CHANGE_COLUMNS}`,
		);
	}
	const hash = createHash("sha256").update(content).digest("hex");
	db.exec("BEGIN IMMEDIATE");
	try {
		const row = db.prepare("SELECT value FROM meta WHERE key = 'change_log_revision'").get() as
			| { value: unknown }
			| undefined;
		if (!row) throw new Error("meta holds no change_log_revision");
		const revision = Number(row.value) + 1;
		db.prepare("UPDATE meta SET value = ? WHERE key = 'change_log_revision'").run(String(revision));
		db.prepare("INSERT INTO memory_v2_changes VALUES (?, ?, 'upsert', ?, 'user_ui', ?, 1)").run(
			revision,
			relative,
			hash,
			now,
		);
		if (tableColumns(db, "memory_v2_quarantined_paths").includes("relative_path")) {
			db.prepare("DELETE FROM memory_v2_quarantined_paths WHERE relative_path = ?").run(relative);
		}
		db.exec("COMMIT");
	} catch (error) {
		db.exec("ROLLBACK");
		throw error;
	}
}

const stampKey = (topic: string, hash: string) => `${topic}\n${hash}`;

class Scope {
	readonly dir: string;
	readonly db: DatabaseSync;
	readonly state: State;
	readonly excluded: Set<string>;

	constructor(dir: string) {
		this.dir = dir;
		this.db = openState(dir);
		this.state = readJson<State>(path.join(dir, STATE_FILE), { tombstones: [], facts: {} });
		this.excluded = excludedPaths(this.db);
	}

	topicFile(topic: string): string {
		return path.join(this.dir, "topics", `${topic}.md`);
	}

	topics(): string[] {
		const dir = path.join(this.dir, "topics");
		if (!fs.existsSync(dir)) return [];
		return fs
			.readdirSync(dir)
			.filter((name) => name.endsWith(".md") && !name.startsWith("."))
			.filter((name) => !this.excluded.has(`topics/${name}`))
			.map((name) => name.slice(0, -3))
			.sort();
	}

	read(topic: string): string | null {
		const file = this.topicFile(topic);
		return fs.existsSync(file) ? fs.readFileSync(file, "utf8") : null;
	}

	/** Writes a changed topic, then the change log row, then the state of this tool. */
	write(topic: string, text: string, now: number): void {
		if (this.excluded.has(`topics/${topic}.md`)) {
			throw new Error(`topic ${topic} was forgotten or is set aside`);
		}
		writeAtomic(this.topicFile(topic), text);
		recordChange(this.db, `topics/${topic}.md`, text, now);
		this.save();
	}

	save(): void {
		writeAtomic(path.join(this.dir, STATE_FILE), `${JSON.stringify(this.state, null, "\t")}\n`);
	}

	tombstone(entry: Tombstone): void {
		const known = this.state.tombstones.find(
			(old) => old.topic === entry.topic && old.statement_key === entry.statement_key,
		);
		if (known && known.retired_at >= entry.retired_at) return;
		this.state.tombstones = this.state.tombstones.filter((old) => old !== known);
		this.state.tombstones.push(entry);
		delete this.state.facts[stampKey(entry.topic, entry.statement_key)];
	}

	close(): void {
		this.db.close();
	}
}

function scopeDirs(root: string, wanted: string[]): { name: string; dir: string }[] {
	const names = ["global"];
	const workspaces = path.join(root, "workspaces");
	if (fs.existsSync(workspaces)) {
		for (const name of fs.readdirSync(workspaces).sort()) names.push(`workspaces/${name}`);
	}
	const chosen = wanted.map((scope) => scope.replace(/^workspace:/u, "workspaces/"));
	return names
		.filter((name) => chosen.length === 0 || chosen.includes(name))
		.map((name) => ({ name, dir: path.join(root, name) }))
		.filter((scope) => fs.existsSync(scope.dir));
}

export function exportTree(root: string, out: string, scopes: string[]): object {
	const report = [];
	for (const { name, dir } of scopeDirs(root, scopes)) {
		if (!fs.existsSync(path.join(dir, "memory_state.sqlite"))) continue;
		const scope = new Scope(dir);
		const live = new Set<string>();
		const stamps: Stamp[] = [];
		for (const topic of scope.topics()) {
			const text = scope.read(topic) ?? "";
			writeAtomic(path.join(out, name, "topics", `${topic}.md`), text);
			for (const fact of scanTopic(text).facts) {
				const hash = keyHash(fact.text);
				live.add(stampKey(topic, hash));
				const created = scope.state.facts[stampKey(topic, hash)];
				if (created !== undefined) stamps.push({ topic, statement_key: hash, created_at: created });
			}
		}
		const tombstones = scope.state.tombstones.filter(
			(entry) => !live.has(stampKey(entry.topic, entry.statement_key)),
		);
		const sidecar: Sidecar = { version: 1, tombstones, facts: stamps };
		writeAtomic(path.join(out, name, TOMBSTONES_FILE), `${JSON.stringify(sidecar, null, 2)}\n`);
		report.push({ scope: name, topics: scope.topics().length, tombstones: tombstones.length });
		scope.close();
	}
	return { ok: true, scopes: report };
}

export function importTree(root: string, from: string, scopes: string[], now: number): object {
	const report = [];
	for (const { name, dir: source } of scopeDirs(from, scopes)) {
		const dir = path.join(root, name);
		if (!fs.existsSync(path.join(dir, "memory_state.sqlite"))) {
			report.push({ scope: name, skipped: "no memory_state.sqlite: run a session there first" });
			continue;
		}
		const scope = new Scope(dir);
		const sidecar = readJson<Sidecar>(path.join(source, TOMBSTONES_FILE), {
			version: 1,
			tombstones: [],
			facts: [],
		});
		const created = new Map(
			(sidecar.facts ?? []).map((stamp) => [stampKey(stamp.topic, stamp.statement_key), stamp.created_at]),
		);
		let added = 0;
		let retired = 0;
		const topicsDir = path.join(source, "topics");
		const names = fs.existsSync(topicsDir) ? fs.readdirSync(topicsDir).sort() : [];
		for (const file of names.filter((entry) => entry.endsWith(".md"))) {
			const topic = file.slice(0, -3);
			if (scope.excluded.has(`topics/${file}`)) continue;
			const remote = fs.readFileSync(path.join(topicsDir, file), "utf8");
			const remoteScan = scanTopic(remote);
			const before = scope.read(topic);
			let text = before ?? `# ${remoteScan.title ?? topic}\n`;
			const live = new Set(scanTopic(text).facts.map((fact) => keyHash(fact.text)));
			for (const fact of remoteScan.facts) {
				const hash = keyHash(fact.text);
				if (live.has(hash)) continue;
				const stamp = created.get(stampKey(topic, hash));
				const gone = scope.state.tombstones.find(
					(entry) => entry.topic === topic && entry.statement_key === hash,
				);
				if (gone && !(stamp !== undefined && stamp > gone.retired_at)) continue;
				text = addFact(text, fact.section, fact.text);
				live.add(hash);
				scope.state.tombstones = scope.state.tombstones.filter((entry) => entry !== gone);
				scope.state.facts[stampKey(topic, hash)] = stamp ?? now;
				added += 1;
			}
			if (text !== before) scope.write(topic, text, now);
		}
		for (const entry of sidecar.tombstones ?? []) {
			const text = scope.read(entry.topic);
			if (text === null || scope.excluded.has(`topics/${entry.topic}.md`)) continue;
			const isLive = scanTopic(text).facts.some((fact) => keyHash(fact.text) === entry.statement_key);
			const age = scope.state.facts[stampKey(entry.topic, entry.statement_key)] ?? 0;
			if (!isLive || age >= entry.retired_at) continue;
			scope.tombstone(entry);
			scope.write(entry.topic, removeFact(text, entry.statement_key), now);
			retired += 1;
		}
		scope.save();
		scope.close();
		report.push({ scope: name, facts_added: added, facts_retired: retired });
	}
	return { ok: true, scopes: report };
}

export function listFacts(root: string, scopes: string[]): object {
	const listed = [];
	for (const { name, dir } of scopeDirs(root, scopes)) {
		if (!fs.existsSync(path.join(dir, "memory_state.sqlite"))) continue;
		const scope = new Scope(dir);
		const topics = scope.topics().map((topic) => {
			const scan = scanTopic(scope.read(topic) ?? "");
			return {
				topic,
				title: scan.title ?? topic,
				facts: scan.facts.map((fact) => ({
					id: keyHash(fact.text),
					section: fact.section,
					statement: fact.text,
				})),
			};
		});
		listed.push({ scope: name, topics });
		scope.close();
	}
	return { ok: true, scopes: listed };
}

type Edit = { action: string; scope: string; topic: string; section: string; text: string; id: string };

export function editFact(root: string, edit: Edit, now: number): object {
	const [target] = scopeDirs(root, [edit.scope]);
	if (!target) throw new Error(`scope ${edit.scope} is not there`);
	const scope = new Scope(target.dir);
	try {
		let text = scope.read(edit.topic) ?? `# ${edit.topic}\n`;
		const facts = scanTopic(text).facts;
		const old = facts.find((fact) => keyHash(fact.text) === edit.id);
		const hash = edit.text ? keyHash(edit.text) : edit.id;
		const result = { ok: true, scope: target.name, topic: edit.topic, fact_id: hash, superseded_id: null as string | null };
		if (edit.action !== "add" && !old) throw new Error(`topic ${edit.topic} holds no fact ${edit.id}`);
		if (edit.action !== "add" && old) {
			text = removeFact(text, edit.id);
			scope.tombstone({
				topic: edit.topic,
				section: old.section,
				statement_key: edit.id,
				retired_at: now,
				...(edit.action === "replace" ? { replaced_by: hash } : {}),
			});
			result.superseded_id = edit.action === "replace" ? edit.id : null;
		}
		const isStated = facts.some((fact) => keyHash(fact.text) === hash);
		if (edit.action !== "retire" && !isStated) {
			text = addFact(text, old?.section ?? edit.section, edit.text.trim());
			scope.state.tombstones = scope.state.tombstones.filter(
				(entry) => !(entry.topic === edit.topic && entry.statement_key === hash),
			);
			scope.state.facts[stampKey(edit.topic, hash)] = now;
		}
		if (text !== scope.read(edit.topic)) scope.write(edit.topic, text, now);
		return result;
	} finally {
		scope.close();
	}
}

function parseArgs(argv: string[]): { words: string[]; flags: Map<string, string[]> } {
	const words: string[] = [];
	const flags = new Map<string, string[]>();
	for (let index = 0; index < argv.length; index += 1) {
		const word = argv[index];
		if (!word.startsWith("--")) {
			words.push(word);
			continue;
		}
		const value = argv[index + 1];
		if (value === undefined || value.startsWith("--")) throw new Error(`${word} needs a value`);
		flags.set(word, [...(flags.get(word) ?? []), value]);
		index += 1;
	}
	return { words, flags };
}

const USAGE = `usage:
  grok-memory-sync.ts export --memory-root <dir> --out <dir> [--scope <name>]...
  grok-memory-sync.ts import --memory-root <dir> --from <dir> [--scope <name>]...
  grok-memory-sync.ts list   --memory-root <dir> [--scope <name>]...
  grok-memory-sync.ts fact add     --memory-root <dir> --scope <name> --topic <t> --section <h> --text <fact>
  grok-memory-sync.ts fact replace --memory-root <dir> --scope <name> --topic <t> --id <id> --text <fact>
  grok-memory-sync.ts fact retire  --memory-root <dir> --scope <name> --topic <t> --id <id>
A scope is global or workspace:<name>. An id is the id that list prints.`;

export function main(argv: string[]): object {
	const { words, flags } = parseArgs(argv);
	const one = (name: string) => {
		const value = flags.get(name)?.[0];
		if (value === undefined) throw new Error(`${name} is required\n${USAGE}`);
		return value;
	};
	const scopes = flags.get("--scope") ?? [];
	const now = Math.floor(Date.now() / 1000);
	const root = one("--memory-root");
	switch (words[0]) {
		case "export":
			return exportTree(root, one("--out"), scopes);
		case "import":
			return importTree(root, one("--from"), scopes, now);
		case "list":
			return listFacts(root, scopes);
		case "fact": {
			const action = words[1];
			if (!["add", "replace", "retire"].includes(action)) throw new Error(USAGE);
			return editFact(
				root,
				{
					action,
					scope: one("--scope"),
					topic: one("--topic"),
					section: action === "add" ? one("--section") : "",
					text: action === "retire" ? "" : one("--text"),
					id: action === "add" ? "" : one("--id"),
				},
				now,
			);
		}
		default:
			throw new Error(USAGE);
	}
}

if (process.argv[1] && path.resolve(process.argv[1]) === import.meta.filename) {
	try {
		console.log(JSON.stringify(main(process.argv.slice(2))));
	} catch (error) {
		console.log(JSON.stringify({ ok: false, error: (error as Error).message }));
		process.exitCode = 1;
	}
}
