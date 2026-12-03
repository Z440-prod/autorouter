import json
"""Regenerates prompts.jsonl: python3 tests/corpus/generate.py (from the repository root)."""
# expect: "free" must not schedule a task; "work" must schedule; "look" must schedule read-only; "any" no requirement yet
free = """hello|hi|hey there|thanks|thank you so much|ok|cool|good morning|how are you|who are you|what can you do
whats happening|what's happening?|what are you doing?|what is it doing|are you still working|is it done yet|any update?
any updates|status|status?|progress|show me the status|check the progress|are you stuck|is this frozen|how long will it take
how far along are you|how much usage remains?|how many tokens were used|what did it cost|what changed?|what happened
why did you stop?|why did it fail?|did the tests pass?|did it work|show me the results|summarize the last task
report the latest results|show the diff|any errors?|what are the blockers|explain the previous result
what do you mean?|what does that mean|which file|i don't understand|continue|continue.|continue please|fix it|do it
cancel|cancel.|stop|stop.|wait|pause|abort|never mind|nevermind|forget it|go|yes|no|yep|sure|go ahead|please continue
can you tell me what is going on|what did you change in the last run|is the build failing|what's the budget
how do I cancel a task|what is a checkpoint|what is autorouter|hmm|lol|wow|bye|good job|nice work""".replace("\n","|").split("|")
trivial = """fix a typo in README.md|fix the typo in the docstring of add|rename the variable x to total in calc.py
change the constant MAX_RETRIES to 5|repair the off-by-one bug in paginate()|add the missing import for os in util.py
run the formatter on src|
update the version to 2.0|bump the version number|remove the unused variable in main.py|delete the dead function old_parse
add a docstring to the Ledger class|increase the timeout to 30 seconds|disable the debug flag|enable strict mode in config|run the linter with --fix on src""".replace("\n","|").split("|")
complex_ = """implement a multi-file feature for exporting ledgers as CSV|continue the previous development phase from the report in docs/phase2.md|repair the architectural defect in the scheduler
refactor the dependency graph so providers do not import the CLI|implement a Rust subsystem for content hashing
develop an application from the specification in SPEC.md
build a REST API for the ledger with tests|migrate the persistence layer to SQLite|harden the sandbox against symlink attacks
add support for multiple repositories|rewrite the parser to handle nested quotes|optimize the search so it is twice as fast
integrate the new authentication provider|debug the deadlock between the writer and the watcher|resume the V6 work in CHECKPOINT.md
complete the remaining items in tasks/todo.md|write integration tests for recovery after a crash|split fusion.py into smaller modules""".replace("\n","|").split("|")
vague = """fix everything|make it faster|continue where we stopped|make the project work|improve this
what's wrong with the parser and can you fix it|why is the test failing? fix it|clean up""".replace("\n","|").split("|")
look = """inspect the repository and list unfinished work|analyze the dependency graph|review the diff for security problems
audit the MCP permissions|explain how routing works in this code|find where tokens are counted|search the code for TODO comments
list the public functions in ledger/core.py|diagnose the failing test without changing anything|summarize the architecture of this project|execute the existing tests|run the tests|run the test suite|run cargo test|run pytest|diagnose why the server crashes in this unfamiliar repository|investigate performance regressions in indexing""".replace("\n","|").split("|")
near = """what did the last run add and remove from the file|why did it update the lockfile? explain|did you fix it? what changed
what happened and what did you change|how do i add retry logic?|can the tests be run? tell me how|what does the formatter do""".replace("\n","|").split("|")
cases = []
def add(category, expect, texts, variants):
    for t in filter(str.strip, texts):
        for v in variants(t):
            cases.append({"category": category, "expect": expect, "text": v})
cap = lambda t: t[0].upper() + t[1:]
chatty = lambda t: [t, cap(t), t.upper(), "  " + t + "  "]
polite = lambda t: [t, cap(t) + ".", "please " + t, "can you " + t + "?", "Hey, could you " + t, "I want you to " + t]
add("conversational", "free", free, chatty)
add("trivial", "work", trivial, polite)
add("complex", "work", complex_, polite)
add("ambiguous", "any", vague, lambda t: [t, cap(t) + "."])
add("investigation", "look", look, polite)
add("mixed", "work", ["what happened? then fix the failing test", "show the status. After that, add retry logic to client.py",
    "It crashes on empty input. Fix it in parser.py.", "Thanks. Now implement the export command"], lambda t: [t])
add("question-about-work", "free", near[:1]+near[3:5]+near[6:], lambda t: [t, cap(t)])
seen, out = set(), []
for c in cases:
    if c["text"] not in seen:
        seen.add(c["text"]); out.append(c)
open("tests/corpus/prompts.jsonl", "w").write("".join(json.dumps(c) + "\n" for c in out))
print(len(out), "cases;", len({" ".join(c["text"].lower().split()).strip(" .?!") for c in out}), "distinct after normalising")
