# Ticket-run exam

Replays finished Tickets through two versions of the implement session and grades each attempt with the tests the real fix added. It asks one question: can a different design finish at least twice as many correct Tickets for the same plan usage, with no drop in quality?

**Status: closed on 2 January 2027. The new design did not meet the goal.** It was cheaper but got one fewer Ticket right and used more input tokens, so the built-in Ticket run stays as it is. Scoring had stopped on 31 December 2026, when the weekly plan limit ran out with 15 of 20 attempts finished, and the owner chose not to run the rest (#2681). The next design is #2682.

## The two versions

| | `today` | `new` |
|---|---|---|
| Builder and fixer | Opus | Sonnet |
| Instructions | thirdshift 0.51.8's own skills | the short steps in `prompts/new-build.md` |
| Review | Standards and Spec reviewers, Opus | one reviewer that must prove each bug with a failing test, Opus |

Both run in headless Claude Code from these prompts. They do not run the `thirdshift` binary, so Delivery, CI, repairs and Codex are not measured.

## Hidden Tickets, November and December

Seven Tickets were finished by both versions:

| | `today` | `new` |
|---|---|---|
| Right | 6 of 7 | 5 of 7 |
| Right before review | 6 of 7 | 5 of 7 |
| List price, waits left out | $35.23 | $24.21 (31% less) |
| List price, waits included | $57.96 | $34.71 (40% less) |
| Input tokens | 42.1 million | 59.9 million (42% more) |
| Right Tickets per list-price dollar | 0.170 | 0.207 (1.2 times) |
| Right Tickets per million input tokens | 0.143 | 0.084 (0.6 times) |

`today` also finished an eighth Ticket, `t011`, right, for $9.47. All Claude use, including the fairness judges and the stopped attempts, was 129.9 million input and 1.7 million output tokens: $80.28 at list price without waits, $122.08 with them. The runs used a flat-fee plan, so these prices only compare the versions. They are not a bill.

Every attempt is in `hidden-results.json`. Seven Tickets are too few to separate two versions that differ by one.

### Not done

The comparison was closed without these, so read the result with them in mind.

- **Five attempts:** `t011` with `new`, and `t015` and `t017` with both versions.
- **Three wrong results nobody has looked into:** `t001` with `new` (1 of 359 tests), and `t007` with both (the same 1 of 4 tests). Each test failed again when rerun alone, but the machine was overloaded by other work at the time.
- **Flagged paths:** seven attempts mention a path outside their own folder. Nobody has read what they did there.
- **Bugs the tests miss:** only the learning Tickets were checked for these.

## Learning Tickets, September and October

On the four Tickets `new` was not tuned on (602, 784, 1053 and 1066, by pull request), both versions got 4 of 4 right. `new` cost $8.74 against $19.09 and used 22.6 million tokens against 31.5 million. Each left two known bugs. The hidden Tickets did not repeat that saving.

`learning-results.json` holds all 38 attempts. There, `lean` is the short steps with an Opus builder, `mix` is the same with a Sonnet builder, and `mix2` is `mix` with a stricter reviewer. `mix2` is the `new` version above.

## Rules to keep

- The list of hidden Tickets, `tickets.json`, is left out on purpose: an agent working on a new design could read it here. The copy on the machine that did the scoring is the one to use. It holds 176 candidates in a fixed order. That exam folder also has the session logs and the finished attempts' commits, and no other copy exists, so keep it until #2682 is settled.
- Reading why a hidden Ticket failed spends that Ticket. Do not use it to judge a later design.
- The score as first graded stays the headline. Any second grading is reported beside it, for both versions alike.

## Running it again

This spends a lot of plan allowance, so get the owner's yes and a limit first. Needs Linux, git, Rust with rustup, ripgrep, a signed-in Claude Code, and `tickets.json` beside `exam.py`.

```sh
export EXAM_LARGE_MODEL=... EXAM_SMALL_MODEL=...   # exact model names, the same ones for a whole comparison
python3 exam.py setup      # prints the account that would be billed
python3 exam.py screen 45  # no Claude use
python3 exam.py score      # uses Claude; picks up where it stopped
python3 exam.py report
```

This copy differs from the script that ran only in taking the model names from the environment.

Before any new comparison:

1. Start in a new folder, or delete the `STOP` file in the old one.
2. Move `LAST_START`, which allows no new attempt after 20:00 on 3 January 2027.
3. Give the script a usage ceiling. It stops only once the plan refuses work or paid extra usage begins, which is too late to protect the rest of the week.

An attempt that is cut off starts again from the beginning. Score a new design on hidden Tickets that were not used here.
