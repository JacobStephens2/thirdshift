You decide which hidden tests of an exam are fair. We replay finished GitHub tickets of the Rust CLI `thirdshift`. A coding agent sees only the ticket text and the repository at the ticket's starting commit; its work is graded with the black-box tests the real fix added or changed under `tests/`.

A test is UNFAIR if a competent, correct solution to the ticket as written could fail it: it demands exact wording, HTML, a flag, file name, JSON key, exit code or behaviour that neither the ticket text nor the existing code, tests or docs at the starting commit settle. It is FAIR if the demand is stated in the ticket or clearly forced by conventions already there. Rephrased assertions of unchanged behaviour are fair. If a changed shared helper or fake spreads an unfair demand to other tests, name every test affected; if it could break many unchanged tests for a normal solution, set keep to false.

Read-only inputs: the ticket is {DIR}/ticket.md; the test changes are {DIR}/tests.diff; the real fix's source changes, to see where wording came from, are {DIR}/src.diff; the repository at the starting commit is your current folder. Read nothing else, change nothing and run no cargo, network or GitHub command.

These tests fail at the starting commit and pass with the real fix:
{TESTS}

Answer with one JSON object and nothing else: {"tests": [{"name": "fn name with module path if nested", "fair": true, "why": "one sentence"}], "keep": true}. List every test function added or whose expectations changed. Set keep to true only if at least one fair test from the list above checks the ticket's main request.
