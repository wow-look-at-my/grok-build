// Run with: node --test scripts/grok-memory-sync.test.ts

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { test } from "node:test";

import {
	addFact,
	editFact,
	exportTree,
	importTree,
	keyHash,
	listFacts,
	removeFact,
	scanTopic,
} from "./grok-memory-sync.ts";

const BUILD = "# Build\n\nHow the workspace builds.\n\n## Commands\n- `cargo check` compiles one crate.\n- A long item\n  that goes on.\n\n```sh\ncargo test\n\n# not a heading\n```\n\n### Flags\n| flag | use |\n| --- | --- |\n| -p | one crate |\n";

/** A scope with the tables this tool writes, and one topic. */
function store(): { root: string; scope: string; db: () => DatabaseSync } {
	const root = fs.mkdtempSync(path.join(os.tmpdir(), "memory-sync-"));
	const scope = path.join(root, "global");
	fs.mkdirSync(path.join(scope, "topics"), { recursive: true });
	const open = () => new DatabaseSync(path.join(scope, "memory_state.sqlite"));
	const db = open();
	db.exec(`
		CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
		INSERT INTO meta VALUES ('change_log_revision', '4');
		CREATE TABLE memory_v2_changes (
			revision INTEGER PRIMARY KEY, relative_path TEXT, operation TEXT, content_hash TEXT,
			origin TEXT, changed_at INTEGER, committed INTEGER
		);
		CREATE TABLE memory_v2_tombstones (relative_path TEXT PRIMARY KEY);
		CREATE TABLE memory_v2_quarantined_paths (relative_path TEXT PRIMARY KEY, reason TEXT);
	`);
	db.close();
	fs.writeFileSync(path.join(scope, "topics/build.md"), BUILD);
	return { root, scope, db: open };
}

const read = (file: string) => fs.readFileSync(file, "utf8");

test("a statement key is the sha256 of the folded statement", () => {
	assert.equal(
		keyHash("  Hello   World "),
		"b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9",
	);
});

test("a topic reads into its facts and not its title, summary or headings", () => {
	const scan = scanTopic(BUILD);
	assert.equal(scan.title, "Build");
	assert.deepEqual(
		scan.facts.map((fact) => [fact.section, fact.text.split("\n")[0]]),
		[
			["Commands", "`cargo check` compiles one crate."],
			["Commands", "A long item"],
			["Commands", "```sh"],
			["Flags", "| flag | use |"],
		],
	);
	assert.equal(scan.facts[1].text, "A long item\n  that goes on.");
});

test("an add and a remove change only the lines of one fact", () => {
	const added = addFact(BUILD, "commands", "`make` builds everything.");
	assert.ok(added.includes("```\n- `make` builds everything.\n\n### Flags"), added);
	assert.equal(removeFact(added, keyHash("`make` builds everything.")), BUILD);
	const made = addFact(BUILD, "Cache", "The cache is sccache.");
	assert.ok(made.endsWith("| -p | one crate |\n\n## Cache\n- The cache is sccache.\n"), made);
});

test("a fact edit writes the file, the change log and the tombstone", () => {
	const { root, scope, db } = store();
	const added = editFact(
		root,
		{ action: "add", scope: "global", topic: "build", section: "Commands", text: "`make` builds everything.", id: "" },
		100,
	) as { fact_id: string };
	assert.equal(added.fact_id, keyHash("`make` builds everything."));
	const check = keyHash("`cargo check` compiles one crate.");
	editFact(root, { action: "retire", scope: "global", topic: "build", section: "", text: "", id: check }, 200);
	const text = read(path.join(scope, "topics/build.md"));
	assert.ok(text.includes("`make` builds everything.") && !text.includes("cargo check"), text);

	const state = db();
	const rows = state.prepare("SELECT * FROM memory_v2_changes ORDER BY revision").all() as Record<string, unknown>[];
	assert.deepEqual(
		rows.map((row) => [row.revision, row.relative_path, row.operation, row.origin, row.committed]),
		[
			[5, "topics/build.md", "upsert", "user_ui", 1],
			[6, "topics/build.md", "upsert", "user_ui", 1],
		],
	);
	const revision = state.prepare("SELECT value FROM meta WHERE key = 'change_log_revision'").get();
	assert.equal((revision as { value: string }).value, "6");
	state.close();

	const out = path.join(root, "tree");
	exportTree(root, out, []);
	const sidecar = JSON.parse(read(path.join(out, "global/tombstones.json")));
	assert.deepEqual(sidecar.tombstones, [
		{ topic: "build", section: "Commands", statement_key: check, retired_at: 200 },
	]);
	assert.deepEqual(sidecar.facts, [
		{ topic: "build", statement_key: added.fact_id, created_at: 100 },
	]);
	assert.equal(read(path.join(out, "global/topics/build.md")), text);
});

test("an import adds what the tree states and retires what it lists", () => {
	const { root, scope } = store();
	const tree = path.join(root, "tree");
	fs.mkdirSync(path.join(tree, "global/topics"), { recursive: true });
	fs.writeFileSync(
		path.join(tree, "global/topics/build.md"),
		"# Build\n\nHow the workspace builds.\n\n## Commands\n- `make` builds everything.\n\n## Cache\n- The cache is sccache.\n",
	);
	fs.writeFileSync(path.join(tree, "global/topics/linker.md"), "# Linker\n\n## Tools\n- The linker is mold.\n");
	const check = keyHash("`cargo check` compiles one crate.");
	fs.writeFileSync(
		path.join(tree, "global/tombstones.json"),
		JSON.stringify({ version: 1, tombstones: [{ topic: "build", section: "Commands", statement_key: check, retired_at: 300 }], facts: [] }),
	);

	const report = importTree(root, tree, [], 400) as { scopes: Record<string, unknown>[] };
	assert.deepEqual(report.scopes, [{ scope: "global", facts_added: 3, facts_retired: 1 }]);
	const text = read(path.join(scope, "topics/build.md"));
	assert.ok(!text.includes("cargo check"), text);
	assert.ok(text.includes("A long item\n  that goes on."), "a fact that the tree lacks stays");
	assert.ok(text.includes("- `make` builds everything.") && text.includes("## Cache\n- The cache is sccache."), text);
	assert.equal(read(path.join(scope, "topics/linker.md")), "# Linker\n\n## Tools\n- The linker is mold.\n");

	// The same tree a second time changes nothing, and the retired fact does not come back.
	fs.appendFileSync(path.join(tree, "global/topics/build.md"), "- `cargo check` compiles one crate.\n");
	const again = importTree(root, tree, [], 500) as { scopes: Record<string, unknown>[] };
	assert.deepEqual(again.scopes, [{ scope: "global", facts_added: 0, facts_retired: 0 }]);
	const listed = listFacts(root, ["global"]) as { scopes: { topics: { topic: string }[] }[] };
	assert.deepEqual(listed.scopes[0].topics.map((topic) => topic.topic), ["build", "linker"]);
});

test("a store with another change log is refused", () => {
	const { root, scope, db } = store();
	const state = db();
	state.exec("ALTER TABLE memory_v2_changes ADD COLUMN extra TEXT");
	state.close();
	assert.throws(
		() =>
			editFact(
				root,
				{ action: "add", scope: "global", topic: "build", section: "Commands", text: "New fact here.", id: "" },
				100,
			),
		/memory_v2_changes has the columns/u,
	);
	assert.ok(fs.existsSync(path.join(scope, "topics/build.md")));
});

test("a forgotten topic is neither exported nor written", () => {
	const { root, db } = store();
	const state = db();
	state.exec("INSERT INTO memory_v2_tombstones VALUES ('topics/build.md')");
	state.close();
	const out = path.join(root, "tree");
	exportTree(root, out, []);
	assert.ok(!fs.existsSync(path.join(out, "global/topics/build.md")));
	assert.throws(
		() =>
			editFact(
				root,
				{ action: "add", scope: "global", topic: "build", section: "Commands", text: "New fact here.", id: "" },
				100,
			),
		/forgotten/u,
	);
});
