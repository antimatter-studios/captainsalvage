#!/usr/bin/env python3
"""Keeps the changelog, the version numbers and the release notes in step.

Release notes list the pull requests merged into a release, and nothing else. They
come from git history: this repository squashes every pull request into one commit
whose subject is the pull request's title, ending in (#number).

    scripts/release.py notes [--from REF] [--to REF]   print pull requests for a range
    scripts/release.py sync                            rebuild the README's list from CHANGELOG.md
    scripts/release.py prepare [VERSION]               gather the fragments, set the version, write the license list
    scripts/release.py prepare --append [VERSION]      add the fragments that remain to a section that exists
    scripts/release.py notes-check [--strict]          flag retired words in the notes a release will say
    scripts/release.py contents [VERSION]              print the next version and what is in it
    scripts/release.py maintenance [REF]               print the entries for pull requests that write no fragment
    scripts/release.py thanks [REF]                    print the thanks to outside contributors `prepare` would write
    scripts/release.py section VERSION                 print a version's CHANGELOG.md section
    scripts/release.py check v0.2.0                    fail unless a tag matches the files
    scripts/release.py next-rc                         print the next release candidate, such as 0.4.0-rc1
    scripts/release.py stamp-rc 0.4.0-rc1              write a release candidate's version into every file
    scripts/release.py version                         print this build's version
    scripts/release.py build                           build the app with that version
    scripts/release.py install user|system             copy the build to ~/Applications or /Applications

scripts/create-release is what you run to cut a release: it calls these.

Every merged pull request is released. Version numbers follow what was merged since the last tag:
a new feature raises the minor number and resets the patch, and every other type (fix, docs, test,
chore, ci, refactor, or none) raises the patch. Several merges take the largest of these, once.
The release commits themselves (`chore(release)`) move nothing. So the number is worked out, and a
build shows the number that code would be released as. Going to 1.0.0 is a deliberate choice that
only the owner makes: name it. A release is a tag and its notes, and has no binaries.

A pull request that is not a feature or a fix has no fragment, so `prepare` lists it itself, from
git, under "Documentation" (docs) or "Maintenance" (test, chore, ci, refactor, anything else) in the
release's section. A release of only such changes is therefore never empty.

When people outside the project worked on the pull requests in a release, `prepare` ends the release's
section with "Thanks to outside contributors": each person with the pull requests they worked on. It is
rendered whole for everything since the last release, so `prepare --append` replaces it. A person is outside when they are not a member of the organisation and are
not a bot, and they opened one of the release's pull requests, wrote one of its commits, appear in a
Co-authored-by trailer on it, or opened a pull request it says it continues ("Continues #340"). It asks
GitHub through `gh`, and refuses, before it changes anything, when any answer fails; a number GitHub
confirms is an issue credits no one. CHANGELOG_CONTRIBUTORS=skip leaves the thanks as the section has them. `scripts/release.py thanks [REF]` prints what it would write.

A release candidate, 0.4.0-rc1, is a release's content under a version that has not been
released. The release pull request keeps VERSION at 0.4.0, and the candidate's tag points at a
commit beside it that says 0.4.0-rc1 everywhere, so a build shows the candidate's number. It
never counts as a release: the next version is worked out from the last plain tag. What a tag or
a version may look like is decided once, by scripts/tag-kind, and this file asks it.

Unreleased changes are fragments in changelog.d/. A release gathers them into CHANGELOG.md, and
the README's list is a copy of the newest versions there, so the two cannot disagree.

`prepare` also writes the license list (THIRD-PARTY-LICENSES.md and the README's table), because
the README names this app's own crates with their version, and a release raises it. That list is read
from the installed npm packages, so `prepare` refuses, before it changes anything, until `npm ci` has run.

`prepare` refuses a version whose section CHANGELOG.md already has. For a release that is not yet
released, such as an integration branch that has taken more pull requests since its candidate was
cut, `prepare --append` adds the fragments that remain to that section and leaves the rest of it.

`notes-check` looks for the words the product has retired in the notes a release will say, the way a
person reading them would. They may appear under "Removed", and in an entry that says it is a rename
("is now called", "are now called", "was renamed", "renamed to"), and nowhere else. It only reports, and
`--strict` makes a finding fail, which is what the cut stage of scripts/create-release uses.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "antimatter-studios/captainsalvage"
CHANGELOG = ROOT / "CHANGELOG.md"
README = ROOT / "README.md"
README_START = "<!-- changelog:start -->"
README_END = "<!-- changelog:end -->"
README_VERSIONS = 10
# Each version's screenshots, in media/changelog/v<version>/, with the table that shows them.
SCREENSHOTS = ROOT / "media/changelog"
SCREENSHOT_TABLE = "screenshots.md"
UNRELEASED = "[Unreleased]"
FRAGMENTS = "changelog.d"
LICENSES = "scripts/licenses.py"
# Words the product no longer uses, and what a note should say instead. A note may use one only
# under "Removed", where saying what is gone is the point. The last one is not a word: it is an
# entry that tells the reader the release does not do what another entry says it does.
RETIRED_VOCABULARY = [
    (re.compile(r"\bcanvas\w*", re.IGNORECASE), "canvas", 'say "Disk Rebuild"'),
    (re.compile(r"\bbasket\w*", re.IGNORECASE), "basket", 'say "treasure list"'),
    (re.compile(r"\binspect raw\b", re.IGNORECASE), "Inspect raw", 'say "Open"'),
    (re.compile(r"\brebuild tree\b", re.IGNORECASE), "Rebuild Tree", 'say "Disk Rebuild"'),
    (re.compile(r"\bnot part of this change\b", re.IGNORECASE), "not part of this change",
     "another entry says the release has it, so drop the sentence or the entry that it contradicts"),
]
VOCABULARY_EXEMPT = "Removed"
# An entry that says it is a rename may name the old word, because that is what it reports.
RENAME_MARKERS = re.compile(r"\b(?:is now called|are now called|was renamed|renamed to)\b", re.IGNORECASE)
NO_CHANGES = "No pull requests merged yet."
SECTION_ORDER = ["Added", "Fixed", "Documentation", "Maintenance"]
SECTION_FOR_TYPE = {"feat": "Added", "fix": "Fixed", "docs": "Documentation"}
# The sections of pull requests that write no fragment: `prepare` writes their entries from git.
SECTIONS_WITHOUT_FRAGMENTS = ("Documentation", "Maintenance")
MAINTENANCE_FRAGMENT = "maintenance.md"
THANKS_HEADING = "Thanks to outside contributors"
ORG = REPO.split("/")[0]
CO_AUTHOR = re.compile(r"^\s*co-authored-by:.*<([^>]+)>", re.IGNORECASE | re.MULTILINE)
NOREPLY = re.compile(r"^(?:\d+\+)?([^@+]+)@users\.noreply\.github\.com$", re.IGNORECASE)
# The generated thanks sit between these, so a rerun replaces only what it wrote.
THANKS_START = "<!-- thanks:start: written by scripts/release.py prepare, which replaces it -->"
THANKS_END = "<!-- thanks:end -->"
THANKS_MARKER = re.compile(r"<!--\s*thanks:(start|end)\b", re.IGNORECASE)
CREDIT_ROW = re.compile(r"^- @[A-Za-z0-9-]+(?:\[bot\])?:")
CONTINUES = re.compile(
    r"\b(?:continues|continuing|takes\s+over|took\s+over|supersedes|carries\s+on|rebased\s+from)\s+(?:pull\s+request\s+)?#(\d+)",
    re.IGNORECASE,
)
SUBJECT = re.compile(r"^(?:(?P<type>[a-z]+)(?P<scope>\([^)]*\))?(?P<breaking>!)?:\s*)?(?P<title>.+?)\s*\(#(?P<number>\d+)\)$")
LEVEL_MAJOR = 3
LEVEL_MINOR = 2
LEVEL_PATCH = 1
LEVEL_NONE = 0
CHANGELOG_HEADER = f"""# Changelog

Each release lists the pull requests merged into it, and nothing else. The same notes
appear on the [releases page](https://github.com/{REPO}/releases). `scripts/release.py`
writes this file.
"""
# What a tag, or a version, may look like is scripts/tag-kind's to say. Beside this file, not under
# ROOT, so a test that points ROOT at a scratch project still asks the real one.
TAG_KIND = Path(__file__).resolve().parent / "tag-kind"
# A release's tag is plain, and tag-kind accepts no other suffix than a candidate's, so a tag with
# a dash is never one. `git describe` would otherwise take a candidate for the last release.
NOT_A_RELEASE = "v*-*"
# The one file that says the version. Everything else is copied from it by `prepare`.
VERSION_FILE = "VERSION"
CARGO_MANIFESTS = ["crates/captainsalvage/Cargo.toml", "src-tauri/Cargo.toml"]
JSON_MANIFESTS = ["src-tauri/tauri.conf.json", "package.json"]
LOCKED_CRATES = ["captain-salvage", "captainsalvage"]
APP_NAME = "Captain Salvage.app"
INSTALL_FOLDERS = {"user": Path.home() / "Applications", "system": Path("/Applications")}
OLD_FINDER_HELPER = "Captain Salvage Finder.app"
LSREGISTER = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"


def parse_subject(subject):
    """A squash commit's subject as a pull request, or None if it did not come from one."""
    match = SUBJECT.match(subject.strip())
    if not match:
        return None
    kind = match["type"] or ""
    if kind == "chore" and match["scope"] == "(release)":
        return None
    title = match["title"]
    return {
        "number": int(match["number"]),
        "section": SECTION_FOR_TYPE.get(kind, "Maintenance"),
        "title": title[0].upper() + title[1:],
    }


def render_notes(pulls, repo=REPO):
    """Pull requests grouped by what they did, newest first within each group."""
    if not pulls:
        return NO_CHANGES + "\n"
    blocks = []
    for section in SECTION_ORDER:
        lines = [
            f"- {pull['title']} ([#{pull['number']}](https://github.com/{repo}/pull/{pull['number']}))"
            for pull in pulls
            if pull["section"] == section
        ]
        if lines:
            blocks.append(f"### {section}\n\n" + "\n".join(lines) + "\n")
    return "\n".join(blocks)


SECTION_HEADING = re.compile(r"^##[ \t]+(.+)$")
LINK_DEFINITION = re.compile(r"^\[[^\]]+\]:\s")


def section_spans(lines):
    """Every `##` section as (its heading's line, the line after it ends). One rule for every reader: a
    section ends at the next `##` heading, or where the link definitions that close the file begin. A link
    definition inside a section, with more of the section after it, is part of the section."""
    tail = len(lines)
    while tail and (not lines[tail - 1].strip() or LINK_DEFINITION.match(lines[tail - 1])):
        tail -= 1
    if not any(LINK_DEFINITION.match(line) for line in lines[tail:]):
        tail = len(lines)
    heads = [i for i, line in enumerate(lines[:tail]) if SECTION_HEADING.match(line)]
    return [(head, heads[k + 1] if k + 1 < len(heads) else tail) for k, head in enumerate(heads)]


def split_sections(text):
    """The changelog's version sections, as (heading, body), in file order."""
    lines = text.split("\n")
    return [(SECTION_HEADING.match(lines[head])[1].strip(), "\n".join(lines[head + 1:end]).strip())
            for head, end in section_spans(lines)]


def join_changelog(sections):
    parts = [CHANGELOG_HEADER]
    for heading, body in sections:
        parts.append(f"## {heading}\n\n{body}\n")
    return "\n".join(parts)


def version_screenshots(folder, heading):
    """The screenshot table kept beside a version's images, or None if it has none."""
    match = re.match(r"^\[(\d[^\]]*)\]", heading)
    if not match:
        return None
    table = folder / f"v{match[1]}" / SCREENSHOT_TABLE
    return table.read_text().strip() if table.exists() else None


def readme_block(sections, limit=README_VERSIONS, screenshots=None):
    """The newest versions for the README, with its headings one level down. With a
    screenshots folder, a version's table from there follows its notes."""
    lines = [
        README_START,
        "",
        "The latest versions. [CHANGELOG.md](CHANGELOG.md) has the full history.",
        "",
    ]
    # The limit is on versions, so [Unreleased] does not push one out.
    unreleased = [item for item in sections if item[0] == UNRELEASED]
    versions = [item for item in sections if item[0] != UNRELEASED]
    for heading, body in [*unreleased, *versions[:limit]]:
        lines.append("### " + re.sub(r"^\[(\d[^\]]*)\]", r"v\1", heading).replace("[", "").replace("]", ""))
        lines.append("")
        lines.append(re.sub(r"^### (.+)$", r"**\1**", body, flags=re.MULTILINE))
        lines.append("")
        table = screenshots and version_screenshots(screenshots, heading)
        if table:
            lines += ["**Screenshots**", "", table, ""]
    lines.append(README_END)
    return "\n".join(lines)


def replace_readme_block(readme, block):
    pattern = re.compile(re.escape(README_START) + r".*?" + re.escape(README_END), re.DOTALL)
    if not pattern.search(readme):
        raise SystemExit("README.md has no changelog markers")
    return pattern.sub(lambda _: block, readme)


def set_versions(files, version):
    """Each manifest's own version. Files maps a path's text; returns the new text."""
    out = {}
    for path, text in files.items():
        if path.endswith("Cargo.toml"):
            out[path] = re.sub(r'(?m)^version = "[^"]+"', f'version = "{version}"', text, count=1)
        elif path == "Cargo.lock":
            for crate in LOCKED_CRATES:
                text = re.sub(rf'(name = "{crate}"\nversion = )"[^"]+"', rf'\1"{version}"', text)
            out[path] = text
        elif path == "package-lock.json":
            out[path] = re.sub(r'"version": "[^"]+"', f'"version": "{version}"', text, count=2)
        else:
            out[path] = re.sub(r'"version": "[^"]+"', f'"version": "{version}"', text, count=1)
    return out


def tag_kind(text):
    """"final" or "candidate" for a tag or version, as scripts/tag-kind says. Raises ValueError,
    carrying its message, for a name it does not understand."""
    done = subprocess.run(["bash", str(TAG_KIND), "v" + text.removeprefix("v")], capture_output=True, text=True)
    if done.returncode != 0:
        raise ValueError(done.stderr.strip())
    return done.stdout.strip()


def base_version(text):
    """The release a version belongs to: 0.4.0 for 0.4.0-rc2, and 0.4.0 for itself."""
    return text.removeprefix("v").split("-", 1)[0]


def is_candidate(text):
    return tag_kind(text) == "candidate"


def parse_version(text):
    """A version's three numbers. A candidate counts as the release it is a candidate for."""
    major, minor, patch = base_version(text).split(".")
    return int(major), int(minor), int(patch)


def next_candidate(version, tags):
    """The version of the next candidate of a release, one past the highest already tagged."""
    taken = []
    for tag in tags:
        # Only a candidate of this release counts, and tag-kind says what one is.
        try:
            if tag.startswith(f"v{version}-rc") and tag_kind(tag) == "candidate":
                taken.append(int(tag.removeprefix(f"v{version}-rc")))
        except ValueError:
            continue
    return f"{version}-rc{max(taken, default=0) + 1}"


def release_level(subjects):
    """How far these squash commits move the version. Every merged pull request is released, so one
    counts as a patch at least. A commit from no pull request, and a release commit, count for nothing."""
    level = LEVEL_NONE
    for subject in subjects:
        if not parse_subject(subject):
            continue
        match = SUBJECT.match(subject.strip())
        if match["breaking"]:
            level = max(level, LEVEL_MAJOR)
        elif match["type"] == "feat":
            level = max(level, LEVEL_MINOR)
        else:
            level = max(level, LEVEL_PATCH)
    return level


def maintenance_fragment(subjects, repo=REPO):
    """The fragment for the merged pull requests that write none (docs, test, chore, ci, refactor and
    the rest), made from their subjects: `### Documentation` and `### Maintenance` entries linking each
    pull request. Empty when there are none."""
    pulls = [parse_subject(subject) for subject in subjects]
    pulls = [pull for pull in pulls if pull and pull["section"] in SECTIONS_WITHOUT_FRAGMENTS]
    return render_notes(pulls, repo) if pulls else ""


class NotFound(SystemExit):
    """GitHub's 404 for a path. Only a pull request's number may be missing, and only when it is an issue."""


def gh_api(path):
    """One GitHub API path through gh, every page of it: a list's pages joined into one list, and an
    object's pages as a list of them. Any failure stops the release; a 404 is NotFound."""
    done = subprocess.run(["gh", "api", "--paginate", path], capture_output=True, text=True)
    if done.returncode != 0:
        kind = NotFound if "HTTP 404" in done.stderr else SystemExit
        raise kind(f"Could not ask GitHub for {path}: {done.stderr.strip()}\n"
                   "CHANGELOG_CONTRIBUTORS=skip leaves the thanks to outside contributors out.")
    decoder, text, at, pages = json.JSONDecoder(), done.stdout.strip(), 0, []
    while at < len(text):
        page, at = decoder.raw_decode(text, at)
        pages.append(page)
        while at < len(text) and text[at].isspace():
            at += 1
    if not pages:
        raise SystemExit(f"GitHub said nothing for {path}.")
    if len(pages) == 1:
        return pages[0]
    if all(isinstance(page, list) for page in pages):
        return [item for page in pages for item in page]
    return pages


def pull_or_issue(api, repo, number):
    """A pull request, or None when GitHub's issues endpoint confirms the number is an issue. A number
    that is neither stops the release, like any other failure."""
    try:
        return api(f"repos/{repo}/pulls/{number}")
    except NotFound:
        try:
            issue = api(f"repos/{repo}/issues/{number}")
        except NotFound:
            raise SystemExit(f"#{number} is neither a pull request nor an issue on GitHub.")
        if issue.get("pull_request") is not None:
            raise SystemExit(f"GitHub lists #{number} as a pull request but would not return it.")
        return None


def pull_commits(api, repo, number, pull):
    """A pull request's commits. GitHub's list stops at 250, so one that fills it is read whole by
    comparing the pull request's base with its head. The comparison is trusted only when it is that pull
    request's commits: as many as GitHub says it has, ending at its head, and starting with the ones the
    list gave, in order. A force-push between the requests, or a base that has taken some of them,
    stops the release rather than credit other commits."""
    count = pull.get("commits")
    if not isinstance(count, int):
        raise SystemExit(f"GitHub did not say how many commits #{number} has.")
    listed = api(f"repos/{repo}/pulls/{number}/commits?per_page=100")
    # The list is the whole pull request only when it has every commit GitHub counts; past 250 it must be
    # full, since it is the start the comparison is held to.
    if count < 250:
        if len(listed) != count:
            raise SystemExit(f"GitHub listed {len(listed)} of #{number}'s {count} commits; ask again once it has settled.")
        return listed
    if len(listed) != 250:
        raise SystemExit(f"GitHub listed {len(listed)} of #{number}'s {count} commits, not the first 250.")
    pages = api(f"repos/{repo}/compare/{pull['base']['sha']}...{pull['head']['sha']}?per_page=100")
    pages = pages if isinstance(pages, list) else [pages]
    commits = [commit for page in pages for commit in page["commits"]]
    if not (len(commits) == count == pages[0].get("total_commits")
            and commits[-1]["sha"] == pull["head"]["sha"]
            and [c["sha"] for c in commits[:len(listed)]] == [c["sha"] for c in listed]):
        raise SystemExit(f"GitHub's comparison for #{number} ({len(commits)} commits) is not the pull "
                         f"request's own {count} commits; ask again once it has settled.")
    return commits


def outside_contributors(commits, api=None, org=ORG, repo=REPO, inside=()):
    """Who outside the organisation worked on these squash commits' pull requests, as
    [(login, [(number, [continued numbers]), ...])], in order of first pull request, one entry per person
    whatever the case of their login, spelt as GitHub spells it. `commits` are (subject, body) pairs.
    Members, bots and noreply@ tool addresses are left out, and so is a Co-authored-by address no login is
    known for, with a warning: membership cannot be told from a name. An issue's number credits no one."""
    trailers = {}
    for subject, body in commits:
        pull = parse_subject(subject)
        if pull:
            trailers.setdefault(pull["number"], []).extend(CO_AUTHOR.findall(body))
    if not trailers:
        return []
    api = api or gh_api
    members = {member["login"].lower() for member in api(f"orgs/{org}/members")}
    members |= {login.lower() for login in inside}
    found, continued, logins_by_email, spelling = {}, {}, {}, {}
    for number in sorted(trailers):
        pull = pull_or_issue(api, repo, number)
        if pull is None:
            print(f"#{number} is an issue, not a pull request; nobody is thanked for it", file=sys.stderr)
            continue
        logins = [pull["user"]["login"]]
        emails = list(trailers[number])
        for commit in pull_commits(api, repo, number, pull):
            if commit.get("author") and commit["author"].get("login"):
                logins.append(commit["author"]["login"])
                logins_by_email[commit["commit"]["author"]["email"].lower()] = commit["author"]["login"]
            emails.extend(CO_AUTHOR.findall(commit["commit"]["message"]))
        for match in dict.fromkeys(int(m) for m in CONTINUES.findall(pull.get("body") or "")):
            earlier = pull_or_issue(api, repo, match) if match != number else None
            if earlier:    # "continues #451" may name an issue, which credits no one
                continued.setdefault(number, []).append(match)
                logins.append(earlier["user"]["login"])
        for login in logins:
            spelling[login.lower()] = login
        found[number] = logins + emails
    credit = {}
    for number, names in found.items():
        for name in names:
            login = name
            if "@" in name:
                noreply = NOREPLY.match(name)
                if noreply:
                    login = noreply[1]
                elif name.lower() in logins_by_email:
                    login = logins_by_email[name.lower()]
                elif name.lower().startswith(("noreply@", "no-reply@")):
                    continue
                else:
                    print(f"#{number}: a Co-authored-by of <{name}> has no GitHub login; not credited", file=sys.stderr)
                    continue
            key = login.lower()
            if key.endswith("[bot]") or key in members:
                continue
            spelling.setdefault(key, login)
            pulls = credit.setdefault(key, [])
            if all(existing != number for existing, _ in pulls):
                pulls.append((number, continued.get(number, [])))
    return [(spelling[key], pulls) for key, pulls in credit.items()]


def thanks_fragment(contributors):
    """The `### Thanks to outside contributors` block, or empty when there is no one to thank."""
    if not contributors:
        return ""
    lines = [f"### {THANKS_HEADING}", "",
             "Thank you to the people outside the project for their work on these pull requests:", ""]
    for login, pulls in contributors:
        work = ", ".join(f"#{n}" + (f" (continuing {', '.join(f'#{was}' for was in earlier)})" if earlier else "")
                         for n, earlier in pulls)
        lines.append(f"- @{login}: {work}")
    return "\n".join(lines) + "\n"


def commits_since(tag, ref="HEAD"):
    """The squash commits since a tag, as (subject, body)."""
    span = f"{tag}..{ref}" if tag else ref
    # Not through git(): Python counts these separators as whitespace, and git() strips it.
    text = subprocess.run(["git", "log", "--first-parent", "--format=%x1e%s%x1f%b", span],
                          cwd=ROOT, check=True, capture_output=True, text=True).stdout
    return [tuple(record.split("\x1f", 1)) for record in text.split("\x1e") if "\x1f" in record]


def approved_thanks(path):
    """A thanks block from a file, as `thanks` printed it, or a refusal before anything changes: the
    heading, then prose, and at least one `- @login: #N` row, with no other heading and no marker."""
    text = path.read_text() if path.is_file() else ""
    lines = text.splitlines()
    problem = None
    if not lines or lines[0] != f"### {THANKS_HEADING}":
        problem = f"does not start with `### {THANKS_HEADING}`"
    elif not any(CREDIT_ROW.match(line) for line in lines):
        problem = "names no one: it has no `- @login: #N` row"
    elif any(line.startswith("#") for line in lines[1:]):
        problem = "has a heading of its own after the thanks"
    elif any(thanks_marker(line) for line in lines):
        problem = "carries a thanks marker, which only `prepare` writes"
    if problem:
        raise SystemExit(f"{path} is not a thanks block: it {problem}. Pass the file `thanks` printed, "
                         "or --no-thanks when the approved list thanks no one.")
    return text


def release_thanks(tag, ref="HEAD"):
    """The thanks for everything since the last release, or None when CHANGELOG_CONTRIBUTORS=skip."""
    if os.environ.get("CHANGELOG_CONTRIBUTORS") == "skip":
        return None
    return thanks_fragment(outside_contributors(commits_since(tag, ref)))


def is_version_heading(line, version):
    """Whether a line is VERSION's `##` heading, read the way changelog-gather.sh reads one: `##`, any
    space or tab, then the version with or without `[` and `v`, up to a bracket or a space."""
    match = re.match(r"^##[ \t\r\f\v]+(.*)$", line)
    return bool(match) and re.split(r"[\[\]\s]", match[1].removeprefix("[").removeprefix("v"))[0] == version


def version_section(lines, version):
    """The lines a version's section spans, (its heading, the line after it ends), or None, by the one rule
    section_spans keeps for every reader."""
    return next(((head, end) for head, end in section_spans(lines) if is_version_heading(lines[head], version)), None)


def thanks_marker(line):
    """"start" or "end" for a line that is a thanks marker, however it is spaced or worded after
    `thanks:start` or `thanks:end`, else None."""
    match = THANKS_MARKER.search(line)
    return match[1].lower() if match else None


def thanks_markers(body, version):
    """The generated thanks' (start, end) line pairs in a section's lines. A marker without its partner
    is refused: replacing up to the section's end would take entries written by hand with it."""
    pairs, start = [], None
    for i, line in enumerate(body):
        kind = thanks_marker(line)
        if kind == "start" and start is None:
            start = i
        elif kind == "end" and start is not None:
            pairs.append((start, i))
            start = None
        elif kind:
            raise SystemExit(f"The {version} section of CHANGELOG.md has a thanks marker without its partner "
                             f"(line {i + 1} of the section): pair {THANKS_START!r} with {THANKS_END!r}, or remove it.")
    if start is not None:
        raise SystemExit(f"The {version} section of CHANGELOG.md opens the generated thanks and never closes them: "
                         f"add {THANKS_END!r} where they end, or remove {THANKS_START!r}.")
    return pairs


def generated_thanks(text, version):
    """The generated thanks in a version's section, without their markers, or empty."""
    lines = text.split("\n")
    span = version_section(lines, version)
    body = lines[span[0] + 1:span[1]] if span else []
    pairs = thanks_markers(body, version)
    if not pairs:
        return ""
    at, after = pairs[0]
    return "\n".join(body[at + 1:after]) + "\n"


def with_thanks(text, version, thanks):
    """CHANGELOG.md with a version's generated thanks, the lines between THANKS_START and THANKS_END,
    replaced by `thanks` rendered for the whole release, at the end of its section; none when `thanks` is
    empty. Everything else in the section, thanks written by hand among it, is left alone."""
    lines = text.split("\n")
    span = version_section(lines, version)
    if span is None:
        raise SystemExit(f"CHANGELOG.md has no section for {version} to thank anyone in.")
    start, end = span
    body = lines[start + 1:end]
    for at, last in reversed(thanks_markers(body, version)):
        body = body[:at] + body[last + 1:]
    while body and not body[-1].strip():
        body.pop()
    if thanks:
        body += ["", THANKS_START, *thanks.rstrip("\n").split("\n"), THANKS_END]
    tail = ["", *lines[end:]] if end < len(lines) else [""]    # a blank line, or the file's last newline
    return "\n".join(lines[:start + 1] + body + tail)


def next_version(manifest, latest_tag, subjects):
    """The version these commits make, and whether that means a new release."""
    if not latest_tag:
        return manifest, True
    major, minor, patch = parse_version(latest_tag)
    if parse_version(manifest) > (major, minor, patch):
        return manifest, True
    level = release_level(subjects)
    # Before 1.0.0, a breaking change is only a new minor version.
    if level == LEVEL_MAJOR and major == 0:
        level = LEVEL_MINOR
    if level == LEVEL_MAJOR:
        return f"{major + 1}.0.0", True
    if level == LEVEL_MINOR:
        return f"{major}.{minor + 1}.0", True
    if level == LEVEL_PATCH:
        return f"{major}.{minor}.{patch + 1}", True
    return f"{major}.{minor}.{patch}", False


def source_version():
    """The one version the project carries, from VERSION. Every manifest copies it."""
    text = (ROOT / VERSION_FILE).read_text().strip()
    try:
        tag_kind(text)
    except ValueError as problem:
        raise SystemExit(f"{VERSION_FILE} must hold one version such as 0.2.0 or 0.2.0-rc1, not {text!r}.\n{problem}")
    if text.startswith("v"):
        raise SystemExit(f"{VERSION_FILE} holds a version, not a tag: {text!r} has no v.")
    return text


def latest_tag():
    done = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v[0-9]*", "--exclude", NOT_A_RELEASE, "HEAD"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    return done.stdout.strip() if done.returncode == 0 else None


def subjects_since(tag, ref="HEAD"):
    span = f"{tag}..{ref}" if tag else ref
    return git("log", "--first-parent", "--format=%s", span).splitlines()


def current_version():
    tag = latest_tag()
    return next_version(source_version(), tag, subjects_since(tag))


def version_at(ref):
    """The next version going by what is on a branch, whatever is checked out."""
    done = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v[0-9]*", "--exclude", NOT_A_RELEASE, ref],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    tag = done.stdout.strip() if done.returncode == 0 else None
    manifest = json.loads(git("show", f"{ref}:src-tauri/tauri.conf.json"))["version"]
    subjects = subjects_since(tag, ref)
    return (*next_version(manifest, tag, subjects), subjects)


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True, text=True).stdout.strip()


def previous_tag(ref):
    """The last release before a ref, or None for the first one."""
    done = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v[0-9]*", "--exclude", NOT_A_RELEASE, f"{ref}^"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    return done.stdout.strip() if done.returncode == 0 else None


def pulls_between(start, end):
    span = f"{start}..{end}" if start else end
    pulls = [parse_subject(line) for line in git("log", "--first-parent", "--format=%s", span).splitlines()]
    return [pull for pull in pulls if pull]


def read_sections():
    return split_sections(CHANGELOG.read_text()) if CHANGELOG.exists() else []


def write_readme():
    """The README's list is a copy of the newest versions in CHANGELOG.md."""
    versions = [item for item in read_sections() if item[0] != UNRELEASED]
    README.write_text(replace_readme_block(README.read_text(), readme_block(versions, screenshots=SCREENSHOTS)))


def command_notes(args):
    end = args.to
    start = args.start if args.start else previous_tag(end)
    sys.stdout.write(render_notes(pulls_between(start, end)))


def write_versions(version):
    """Copies one version into every manifest and lock file, and VERSION itself."""
    names = [*CARGO_MANIFESTS, *JSON_MANIFESTS, "Cargo.lock", "package-lock.json"]
    names = [name for name in names if (ROOT / name).exists()]
    new = set_versions({name: (ROOT / name).read_text() for name in names}, version)
    for name, text in new.items():
        (ROOT / name).write_text(text)
    (ROOT / VERSION_FILE).write_text(version + "\n")


def command_sync(_):
    """Makes every file carry VERSION, and the README match the changelog."""
    write_versions(source_version())
    write_readme()


def command_contents(args):
    version, release, subjects = version_at("origin/main")
    if args.version:
        version = args.version.removeprefix("v")
    elif not release:
        raise SystemExit("Nothing to release: no pull request has merged since the last tag.")
    print(version)
    for subject in subjects:
        print(subject)


def command_maintenance(args):
    """Prints the entries `prepare` would write for the pull requests that have no fragment, going by
    what is committed at a ref (default origin/main) since its last release."""
    print(maintenance_fragment(version_at(args.ref)[2]), end="")


def command_thanks(args):
    """Prints the thanks `prepare` would write, going by what is committed at a ref since its last release."""
    done = subprocess.run(
        ["git", "describe", "--tags", "--abbrev=0", "--match", "v[0-9]*", "--exclude", NOT_A_RELEASE, args.ref],
        cwd=ROOT, capture_output=True, text=True,
    )
    print(release_thanks(done.stdout.strip() if done.returncode == 0 else None, args.ref) or "", end="")


def command_section(args):
    version = args.version.removeprefix("v")
    lines = CHANGELOG.read_text().split("\n") if CHANGELOG.exists() else []
    span = version_section(lines, version)
    if span is None:
        raise SystemExit(f"CHANGELOG.md has no section for {version}")
    print("\n".join(lines[span[0] + 1:span[1]]).strip())


def command_version(_):
    print(current_version()[0])


def command_build(_):
    # The build carries the version the files carry, never a number worked out from pull
    # requests that have not been prepared into a release yet.
    version = source_version()
    print(f"Building version {version}")
    config = json.dumps({"version": version})
    subprocess.run(["npx", "tauri", "build", "--bundles", "app", "--config", config], cwd=ROOT, check=True)
    # The Finder extension goes inside, and the app is signed, when signing material is given.
    subprocess.run([str(ROOT / "macos/finder/package.sh"), str(built_app())], cwd=ROOT, check=True)


def command_next_rc(_):
    """The version of the next candidate of the release VERSION names. VERSION must be plain: a
    candidate is cut from the release's own pull request, which says the release's number."""
    version = source_version()
    if is_candidate(version):
        raise SystemExit(f"{VERSION_FILE} says {version}, which is already a candidate. Cut one from the release's own branch.")
    print(next_candidate(version, git("tag", "--list", f"v{version}-rc*").splitlines()))


def command_stamp_rc(args):
    """Writes a candidate's version into VERSION and every manifest and lock file, so a build of
    that commit carries it. Only a candidate of the release VERSION names is accepted: this is
    not a way to set any other number."""
    candidate = args.version.removeprefix("v")
    released = source_version()
    try:
        wanted_a_candidate = is_candidate(candidate)
    except ValueError as problem:
        raise SystemExit(f"{args.version} is not a release candidate such as {released}-rc1.\n{problem}")
    if is_candidate(released) or not wanted_a_candidate:
        raise SystemExit(f"{args.version} is not a release candidate such as {released}-rc1")
    if base_version(candidate) != released:
        raise SystemExit(f"{candidate} is a candidate of {base_version(candidate)}, but {VERSION_FILE} says {released}")
    write_versions(candidate)
    print(f"Every file carries {candidate}.")


def require_npm_packages():
    """The license list is read from the installed npm packages, so it cannot be written without them."""
    if not (ROOT / "node_modules").is_dir():
        raise SystemExit("node_modules is not here, and the license list is read from the npm packages in it. "
                         "Run `npm ci`, then run this again. Nothing was changed.")


def write_licenses():
    """Writes THIRD-PARTY-LICENSES.md and the README's list. The README names this app's own crates with
    their version, so a release that raises the version leaves the list out of date until this runs."""
    done = subprocess.run([sys.executable, str(ROOT / LICENSES), "write"], cwd=ROOT)
    if done.returncode != 0:
        raise SystemExit(f"{LICENSES} write failed, so the license list is out of date. Fix what it said, then run it again.")


def command_prepare(args):
    if args.version:
        version = args.version.removeprefix("v")
    elif args.append:
        # The section being added to is the release this branch is making, and VERSION says which.
        version = base_version(source_version())
    else:
        version, release = current_version()
        if not release:
            raise SystemExit("Nothing to release: no pull request has merged since the last tag.")
    # Everything that can be known to fail is checked before the first file changes.
    require_npm_packages()
    gather = ["bash", str(ROOT / "scripts/changelog-gather.sh"), *(["--append"] if args.append else []), version]
    # The pull requests that write no fragment are listed from git, in a fragment of their own that
    # the gathering takes with the rest and deletes.
    extra = maintenance_fragment(subjects_since(latest_tag()))
    # The people outside the project who worked on the release, asked of GitHub before anything changes.
    # Not a fragment: it is rendered whole for the release, after the gathering, so `--append` replaces
    # it instead of adding to it, and a fragment of that name is never touched.
    # A thanks file is the block create-release showed and the owner approved: it is written as it is, and
    # GitHub is not asked again, so what goes out is what was approved.
    # --no-thanks is that list thanking no one.
    thanks_file = getattr(args, "thanks_file", None)
    if getattr(args, "no_thanks", False):
        thanks = ""
    elif thanks_file:
        thanks = approved_thanks(Path(thanks_file))
    else:
        thanks = release_thanks(latest_tag())
    # CHANGELOG.md is kept as bytes, so a failure puts back exactly what was there, line endings included,
    # and is written back with the line endings it had.
    kept_changelog = CHANGELOG.read_bytes() if CHANGELOG.exists() else None
    newline = "\r\n" if kept_changelog and b"\r\n" in kept_changelog else "\n"
    before = CHANGELOG.read_text() if kept_changelog is not None else None
    if args.append and (before is None or version_section(before.split("\n"), version) is None):
        raise SystemExit(f"CHANGELOG.md has no section for {version} to append to. Run without --append to write one")
    # The generated thanks live only in CHANGELOG.md, so a fragment that carries one of their markers would
    # be gathered into the section and break the pairing there: it is refused before anything is written.
    fragments_dir = ROOT / FRAGMENTS
    for fragment in sorted(fragments_dir.glob("*.md")) if fragments_dir.is_dir() else []:
        if fragment.name != "README.md":
            for number, line in enumerate(fragment.read_text().splitlines(), 1):
                if thanks_marker(line):
                    raise SystemExit(f"{FRAGMENTS}/{fragment.name}:{number} carries a thanks marker, which only "
                                     "`prepare` writes, in CHANGELOG.md. Remove it from the fragment.")
    # The gathering appends a heading's new entries after whatever ends that heading, so the generated
    # thanks are lifted out of the section first: a new entry cannot land inside them. They go back after,
    # rendered afresh, or as they were when the lookup is skipped. Unpaired markers are refused here.
    lifted = generated_thanks(before, version) if before is not None else ""
    # What the gathering may change, kept so that a failed one leaves everything as it was: CHANGELOG.md,
    # the fragments it deletes, and the index it stages their deletion in.
    index = Path(git("rev-parse", "--path-format=absolute", "--git-path", "index"))
    kept_index = index.read_bytes() if index.exists() else None
    kept_fragments = {path: path.read_bytes() for path in fragments_dir.glob("*.md")} if fragments_dir.is_dir() else {}
    # A fragment of the same name written by hand is a fragment like any other: this one takes a free name,
    # and a failed gathering removes only what this run wrote.
    created = None
    if extra:
        fragments_dir.mkdir(exist_ok=True)
        stem, suffix, n = Path(MAINTENANCE_FRAGMENT).stem, Path(MAINTENANCE_FRAGMENT).suffix, 0
        created = fragments_dir / MAINTENANCE_FRAGMENT
        while created.exists():
            n += 1
            created = fragments_dir / f"{stem}-{n}{suffix}"
        created.write_text(extra)
    if lifted:
        CHANGELOG.write_text(with_thanks(before, version, ""), newline=newline)
    done = subprocess.run(gather, cwd=ROOT)
    if done.returncode != 0:
        if created:
            created.unlink(missing_ok=True)
        if kept_changelog is not None:
            CHANGELOG.write_bytes(kept_changelog)
        for path, data in kept_fragments.items():
            if not path.exists() or path.read_bytes() != data:
                path.write_bytes(data)
        if kept_index is not None:
            index.write_bytes(kept_index)
        raise SystemExit(done.returncode)
    block = thanks if thanks is not None else lifted
    if thanks is not None or lifted:
        CHANGELOG.write_text(with_thanks(CHANGELOG.read_text(), version, block), newline=newline)
    write_readme()
    write_versions(version)
    write_licenses()


def vocabulary_findings(text, source, first_line=1):
    """The retired words in some notes, as (source, line, word, advice, text). Notes are `### Heading`
    sections of entries. A retired word may be named in a "Removed" entry, and in an entry that says it is
    a rename, which is any list item containing one of RENAME_MARKERS, in the lines of that one item."""
    section = None
    entry = None  # the id of the list item a line belongs to
    lines = []  # (number, line, section, entry)
    entry_text = {}
    for number, line in enumerate(text.splitlines(), first_line):
        if section == THANKS_HEADING:
            line = CREDIT_ROW.sub("- ", line)    # a person's handle is theirs, not the product's words
        heading = re.match(r"^###\s+(.+?)\s*$", line)
        if heading or re.match(r"^##\s", line):
            section = heading[1] if heading else None
            entry = None
            continue
        if line.startswith("- "):
            entry = number
        elif line.strip() and not line[0].isspace():
            entry = None
        if entry is not None:
            entry_text[entry] = entry_text.get(entry, "") + line + "\n"
        lines.append((number, line, section, entry))
    found = []
    for number, line, section, entry in lines:
        if section == VOCABULARY_EXEMPT or (entry is not None and RENAME_MARKERS.search(entry_text[entry])):
            continue
        for pattern, word, advice in RETIRED_VOCABULARY:
            if pattern.search(line):
                found.append((source, number, word, advice, line.strip()))
    return found


def changelog_section_lines(version):
    """A version's section of CHANGELOG.md as (the number of its first line, its text), or None."""
    if not CHANGELOG.exists():
        return None
    lines = CHANGELOG.read_text().splitlines()
    span = version_section(lines, version)
    if span is None:
        return None
    return span[0] + 1, "\n".join(lines[span[0]:span[1]])


def fragments_in(ref):
    """The fragments, as (path, text): those committed at a ref, or those in the working tree."""
    if ref:
        names = git("ls-tree", "-r", "--name-only", ref, "--", FRAGMENTS).splitlines()
        return [(name, git("show", f"{ref}:{name}")) for name in names
                if name.endswith(".md") and not name.endswith("/README.md")]
    folder = ROOT / FRAGMENTS
    return [(f"{FRAGMENTS}/{path.name}", path.read_text()) for path in sorted(folder.glob("*.md"))
            if path.name != "README.md"] if folder.is_dir() else []


def command_notes_check(args):
    """Reports retired words in the notes a release will say: the fragments waiting to be gathered, and,
    unless --fragments names a ref, the changelog section of the release VERSION names or --version
    does. A release that is already tagged has said what it said, so its section is left alone unless
    --version names it. Exits 1 on --strict."""
    found = []
    for path, text in fragments_in(args.fragments):
        found += vocabulary_findings(text, path)
    if not args.fragments:
        version = args.version.removeprefix("v") if args.version else base_version(source_version())
        released = bool(git("tag", "--list", f"v{version}"))
        section = None if released and not args.version else changelog_section_lines(version)
        if section:
            found += vocabulary_findings(section[1], "CHANGELOG.md", section[0])
    actions = os.environ.get("GITHUB_ACTIONS") == "true"
    for source, number, word, advice, line in found:
        message = f'"{word}" outside Removed or a rename: {advice}.'
        print(f"{source}:{number}: {message}\n    {line[:160]}")
        if actions:
            print(f"::warning file={source},line={number}::{message}")
    if found:
        print(f"notes-check: {len(found)} place(s) use retired words. A note may name one only under Removed, or in an entry that says it is a rename.", file=sys.stderr)
        if args.strict:
            raise SystemExit(1)
    else:
        print("notes-check: the notes use none of the retired words.")


def command_check(args):
    """Every manifest and lock file must carry VERSION. Given a tag, the tag must be it too,
    and the changelog and README must describe it. A candidate's tag, v0.4.0-rc1, needs the
    files to say 0.4.0-rc1, and the changelog and README to describe 0.4.0, the release it is
    a candidate for. A release's tag must be plain: no file may still say a candidate. Runs on
    every pull request, so drift fails before it merges."""
    version = source_version()
    problems = []
    for name, found in manifest_versions():
        if found != version:
            problems.append(f"{name} says {found}")
    if args.tag:
        tag = args.tag.removeprefix("v")
        try:
            tag_kind(tag)
        except ValueError as problem:
            # A name tag-kind does not understand is refused, whatever else is true of it.
            problems.append(str(problem).replace("\n", " "))
        else:
            if tag != version:
                problems.append(f"the tag is {tag}, but {VERSION_FILE} says {version}")
            described = base_version(tag)
            if not any(heading.startswith(f"[{described}]") for heading, _ in read_sections()):
                problems.append(f"CHANGELOG.md has no section for {described}")
            if f"### v{described}" not in README.read_text():
                problems.append(f"README.md has no section for {described}")
    if problems:
        raise SystemExit("the version is not one number everywhere: " + "; ".join(problems))
    print(f"Every file carries {version}.")


def manifest_versions():
    """The version each manifest and lock file states, as (name, version) pairs."""
    found = []
    for name in CARGO_MANIFESTS:
        match = re.search(r'(?m)^version = "([^"]+)"', (ROOT / name).read_text())
        found.append((name, match[1] if match else None))
    for name in JSON_MANIFESTS:
        found.append((name, json.loads((ROOT / name).read_text()).get("version")))
    for crate in LOCKED_CRATES:
        match = re.search(rf'name = "{crate}"\nversion = "([^"]+)"', (ROOT / "Cargo.lock").read_text())
        found.append((f"Cargo.lock ({crate})", match[1] if match else None))
    if (ROOT / "package-lock.json").exists():
        lock = json.loads((ROOT / "package-lock.json").read_text())
        found.append(("package-lock.json", lock.get("version")))
        found.append(("package-lock.json (root package)", lock.get("packages", {}).get("", {}).get("version")))
    return found


def running_programs():
    """The path of every program running now, for this user or any other."""
    listed = subprocess.run(["ps", "-axo", "comm="], capture_output=True, text=True, check=True)
    return [line.strip() for line in listed.stdout.splitlines()]


def install_app(source, folder, running):
    """Copies the built app into folder, replacing the copy there. The new copy is written
    next to the old one and swapped in, so a failed copy leaves the old one as it was.
    Returns the installed path, or raises SystemExit with what to do."""
    source, folder = Path(source), Path(folder)
    if not (source / "Contents/Info.plist").is_file():
        raise SystemExit(f"There is no build at {source}. Run `npm run app` first.")
    target = folder / source.name
    inside = str(target) + "/"
    if any(program.startswith(inside) for program in running):
        raise SystemExit(f"{target} is running. Quit it, then install again.")
    try:
        folder.mkdir(parents=True, exist_ok=True)
        staging = folder / f".{source.name}.installing"
        old = folder / f".{source.name}.old"
        for leftover in (staging, old):
            if leftover.exists():
                shutil.rmtree(leftover)
        # ditto keeps the bundle's symlinks, permissions and extended attributes.
        subprocess.run(["ditto", str(source), str(staging)], check=True)
        if target.exists():
            os.rename(target, old)
        os.rename(staging, target)
        if old.exists():
            shutil.rmtree(old)
    except PermissionError:
        raise SystemExit(f"You cannot write to {folder}. Use an administrator account, or install for this user only.")
    return target


def retire_finder_helper(folder):
    """The Finder helper used to be an app of its own, with the identifier the app now has.
    Two apps with one identifier confuse macOS, so the old helper goes."""
    old = Path(folder) / OLD_FINDER_HELPER
    if not old.exists():
        return None
    if Path(LSREGISTER).exists():
        subprocess.run([LSREGISTER, "-u", str(old)], check=False, capture_output=True)
    shutil.rmtree(old)
    return old


def built_app():
    """Where `build` leaves the app: in CARGO_TARGET_DIR when that is set, as `build` itself reads it."""
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target")
    return target / "release/bundle/macos" / APP_NAME


def command_install(args):
    folder = INSTALL_FOLDERS[args.where]
    target = install_app(built_app(), folder, running_programs())
    if Path(LSREGISTER).exists():
        subprocess.run([LSREGISTER, "-f", "-R", "-trusted", str(target)], check=False)
    extension = target / "Contents/PlugIns/Captain Salvage.appex"
    if extension.exists():
        subprocess.run(["pluginkit", "-a", str(extension)], check=False)
    retired = retire_finder_helper(folder)
    if retired:
        print(f"Removed {retired}: the Finder extension is inside the app now")
    print(f"Installed {target}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(required=True)
    notes = commands.add_parser("notes")
    notes.add_argument("--from", dest="start")
    notes.add_argument("--to", default="HEAD")
    notes.set_defaults(run=command_notes)
    commands.add_parser("next-rc").set_defaults(run=command_next_rc)
    stamp = commands.add_parser("stamp-rc")
    stamp.add_argument("version")
    stamp.set_defaults(run=command_stamp_rc)
    commands.add_parser("sync").set_defaults(run=command_sync)
    prepare = commands.add_parser("prepare")
    prepare.add_argument("version", nargs="?")
    prepare.add_argument("--append", action="store_true",
                         help="Add the remaining fragments to the version's existing section.")
    approved = prepare.add_mutually_exclusive_group()
    approved.add_argument("--thanks-file",
                          help="Write this approved thanks block, as `thanks` printed it, instead of asking GitHub.")
    approved.add_argument("--no-thanks", action="store_true",
                          help="The approved list thanks no one: write no thanks, and do not ask GitHub.")
    prepare.set_defaults(run=command_prepare)
    notes_check = commands.add_parser("notes-check")
    notes_check.add_argument("--version", help="The release whose changelog section is read. Default: VERSION's.")
    notes_check.add_argument("--fragments", metavar="REF", help="Read the fragments committed at REF, and nothing else.")
    notes_check.add_argument("--strict", action="store_true", help="Exit 1 when a retired word is found.")
    notes_check.set_defaults(run=command_notes_check)
    check = commands.add_parser("check")
    check.add_argument("tag", nargs="?", help="A release tag, when checking a release.")
    check.set_defaults(run=command_check)
    contents = commands.add_parser("contents")
    contents.add_argument("version", nargs="?")
    contents.set_defaults(run=command_contents)
    maintenance = commands.add_parser("maintenance")
    maintenance.add_argument("ref", nargs="?", default="origin/main")
    maintenance.set_defaults(run=command_maintenance)
    thanks = commands.add_parser("thanks")
    thanks.add_argument("ref", nargs="?", default="HEAD")
    thanks.set_defaults(run=command_thanks)
    section = commands.add_parser("section")
    section.add_argument("version")
    section.set_defaults(run=command_section)
    commands.add_parser("version").set_defaults(run=command_version)
    commands.add_parser("build").set_defaults(run=command_build)
    install = commands.add_parser("install")
    install.add_argument("where", choices=sorted(INSTALL_FOLDERS))
    install.set_defaults(run=command_install)
    args = parser.parse_args()
    args.run(args)


if __name__ == "__main__":
    main()
