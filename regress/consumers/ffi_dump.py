"""Calls every exported function of the C ABI on a project and writes the answers down.

    python ffi_dump.py --lib LIB --header rustlyn.h --root PROJECT --cache DIR --out FILE

The structures and functions are read from the header, so what is checked is what a C program
gets: a layout that does not match the header shows as nonsense or a crash.
"""

import argparse
import ctypes as C
import hashlib
import json
import pathlib
import random
import re

from lspclient import load_text
from session import LIBRARY

SCALARS = {
    "uint8_t": C.c_uint8, "uint16_t": C.c_uint16, "uint32_t": C.c_uint32, "uint64_t": C.c_uint64,
    "int32_t": C.c_int32, "size_t": C.c_size_t, "bool": C.c_bool,
}
ONLY_FOUR = ("RlnStatus",)


class Header:
    """The declarations of the header as ctypes."""

    def __init__(self, path):
        text = pathlib.Path(path).read_text("utf-8")
        text = re.sub(r"//[^\n]*", "", text)
        text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
        self.structs = {}
        self.fields = {}
        for name in re.findall(r"typedef enum (\w+)", text):
            SCALARS[name] = C.c_int
        for name, body in re.findall(r"typedef struct (\w+) \{(.*?)\} \1;", text, flags=re.S):
            fields = []
            for line in body.split(";"):
                line = " ".join(line.split())
                if not line:
                    continue
                match = re.match(r"(const )?(\w+)( const)? ?(\*)?(\w+)$", line)
                fields.append((match.group(5), self.type(match.group(2), 1 if match.group(4) else 0)))
            struct = type(name, (C.Structure,), {"_fields_": fields})
            self.structs[name] = struct
            self.fields[name] = fields
        self.functions = {}
        for result, star, name, arguments in re.findall(r"^(\w+) (\*?)(rln_\w+)\((.*?)\);", text, flags=re.S | re.M):
            params = []
            for item in arguments.split(","):
                item = " ".join(item.split())
                if item == "void":
                    continue
                stars = item.count("*")
                base, last = re.match(r"(?:const )?(\w+)[ *]*(?:const)?[ *]*(\w+)$", item).groups()
                params.append((last, base, stars))
            self.functions[name] = (result, bool(star), params)

    def type(self, name, stars):
        if name == "char":
            return C.c_char_p if stars == 1 else C.POINTER(C.c_char_p)
        base = SCALARS.get(name) or self.structs.get(name)
        if name == "RlnSession":
            return C.c_void_p
        return C.POINTER(base) if stars else base

    def bind(self, path):
        lib = C.CDLL(str(path))
        for name, (result, star, params) in self.functions.items():
            function = getattr(lib, name)
            function.argtypes = [self.type(base, stars) for _, base, stars in params]
            function.restype = C.c_void_p if star else None if result == "void" else self.type(result, 0)
        return lib


def plain(value, strings=None):
    """A structure as lists and dictionaries, with its texts read out of its table of strings."""
    if not isinstance(value, C.Structure):
        return value
    kind = type(value).__name__
    names = [name for name, _ in value._fields_]
    if kind == "RlnString":
        return C.string_at(value.bytes, value.length).decode("utf-8") if value.bytes else None
    if "strings" in names:
        strings = C.string_at(value.strings, value.strings_length) if value.strings else b""
    if kind == "RlnText":
        return (strings or b"")[value.offset:value.offset + value.length].decode("utf-8")
    result = {}
    for at, name in enumerate(names):
        if name in ("strings", "strings_length"):
            continue
        item = getattr(value, name)
        if isinstance(item, C._Pointer):
            count = getattr(value, names[at + 1])
            result[name] = [plain(item[index], strings) for index in range(count)] if item else []
        else:
            result[name] = plain(item, strings)
    return result


class Dump:
    def __init__(self, args):
        self.header = Header(args.header)
        self.lib = self.header.bind(args.lib)
        self.root = pathlib.Path(args.root).resolve()
        self.answers = {}
        self.called = {}
        self.random = random.Random(args.seed)
        self.args = args
        self.session = None
        self.free_of = {}
        for name, (_, _, params) in self.header.functions.items():
            if name.endswith("_free") and len(params) == 1 and params[0][2] == 0:
                self.free_of[params[0][1]] = getattr(self.lib, name)

    def record(self, key, value):
        text = json.dumps(value, ensure_ascii=False, sort_keys=True)
        for spelled in (str(self.root), str(self.root).replace("\\", "/")):
            text = text.replace(json.dumps(spelled, ensure_ascii=False)[1:-1], "<ROOT>")
        if key in self.answers and self.answers[key] != text:
            key += f" #{len(self.answers)}"
        self.answers[key] = text

    def error(self):
        found = self.lib.rln_last_error(self.session)
        text = plain(found)
        self.lib.rln_text_free(found)
        return text

    def call(self, name, key, *arguments, keep=None):
        """Calls `name` with the session and its out parameter, and records the status and the answer."""
        _, _, params = self.header.functions[name]
        self.called[name] = self.called.get(name, 0) + 1
        function = getattr(self.lib, name)
        given = [self.session] if params and params[0][1] == "RlnSession" else []
        given += [item.encode("utf-8") if isinstance(item, str) else item for item in arguments]
        out = None
        if params[-1][0] == "out":
            out = (self.header.structs.get(params[-1][1]) or SCALARS[params[-1][1]])()
            given.append(C.byref(out))
        status = function(*given)
        value = None
        if out is not None:
            value = plain(out) if isinstance(out, C.Structure) else out.value
            if status == 0 and type(out).__name__ in self.free_of:
                self.free_of[type(out).__name__](out)
        elif isinstance(status, C.Structure):
            value = plain(status)
            self.lib.rln_text_free(status)
            status = 0
        shown = keep(value) if keep and value is not None else value
        self.record(f"{name} {key}", [status, shown] if status == 0 else [status, self.error()])
        return value if status == 0 else None

    def names(self, *texts):
        array = (C.c_char_p * max(1, len(texts)))(*[text.encode("utf-8") for text in texts])
        return array

    def run(self):
        lib, root = self.lib, self.root
        self.record("counts", {name: getattr(lib, name)() for name, (_, _, params) in self.header.functions.items()
                               if not params})
        for name, (_, _, params) in self.header.functions.items():
            if not params:
                self.called[name] = 1
        self.record("no session", [lib.rln_session_new(None, None, None, 0)])
        self.session = lib.rln_session_new(str(root).encode(), self.args.cache.encode(), None, 0)
        self.called["rln_session_new"] = 1
        self.call("rln_session_share_assembly_cache", "", self.args.cache + "/assemblies")
        self.call("rln_session_share_assembly_cache", "again", self.args.cache + "/assemblies")
        files = sorted(p for p in root.rglob("*.cs") if not {"obj", "bin", ".git"} & set(p.relative_to(root).parts))
        paths = self.names(*map(str, files))
        fit = [p for p in files if 1500 < p.stat().st_size < 60_000]
        chosen = sorted(self.random.sample(fit, min(self.args.files, len(fit))))

        # Before the project is indexed and compiled, there are refusals with a status and a text.
        first = str(chosen[0])
        self.call("rln_classify", "not open", first, None, 0, 100) if len(self.header.functions["rln_classify"][2]) == 6 \
            else self.call("rln_classify", "not open", first, 0, 100)
        self.call("rln_open", "", first)
        self.call("rln_open", "nowhere", str(root / "No.cs"))
        self.call("rln_definition", "not indexed", first, 100)
        self.call("rln_definition_in", "not compiled", first, None, 100)
        self.call("rln_diagnostics", "not compiled", first, None)
        self.call("rln_load_compilation", "none", keep=lambda value: 0)

        report = self.call("rln_reindex", "", paths, len(files))
        self.call("rln_definition", "indexed", first, 100)
        self.call("rln_reindex", "again", paths, len(files))
        compiled = self.call("rln_compile", "", paths, len(files), keep=self.timeless)
        self.call("rln_compile", "again", paths, len(files), keep=self.timeless)
        print("indexed", report, "compiled", compiled, flush=True)
        for path in chosen:
            self.file(path)
        for pattern in ("", "Get", "gTS", "logger", "nothing_like_this", chosen[0].stem):
            for kind in range(4):
                self.call("rln_search", f"'{pattern}' {kind}", pattern, kind, 60)
        self.filtering()
        self.assemblies(chosen)
        self.call("rln_save_compilation", "")
        lib.rln_cancel_code_lens(self.session)
        self.called["rln_cancel_code_lens"] = 1
        self.call("rln_warm", "", str(chosen[1]))
        for path in chosen:
            lib.rln_close(self.session, str(path).encode())
        self.called["rln_close"] = len(chosen)
        self.call("rln_outline", "closed", str(chosen[1]))
        stats = lib.rln_statistics(self.session)
        self.called["rln_statistics"] = 1
        self.notes = {"statistics": plain(stats)}
        self.hot(paths, len(files), chosen)
        lib.rln_session_free(self.session)
        lib.rln_session_free(None)
        self.called["rln_session_free"] = 2

        # A second session, from what the first one left.
        self.session = lib.rln_session_new(str(root).encode(), self.args.cache.encode(), None, 0)
        loaded = self.call("rln_load_compilation", "warm", keep=self.timeless)
        self.notes["warm"] = loaded
        if loaded is not None:
            self.call("rln_open", "warm", first)
            self.call("rln_diagnostics", "warm", first, None)
        lib.rln_session_free(self.session)

    @staticmethod
    def timeless(value):
        return {name: item for name, item in value.items() if name != "milliseconds"}

    def file(self, path):
        text = load_text(path)
        name = str(path)
        key = path.relative_to(self.root).as_posix()
        size = len(text.encode("utf-16-le")) // 2
        self.call("rln_open_text", key, name, text)
        self.call("rln_set_text", key, name, text)
        self.call("rln_outline", key, name)
        extra = [None] if len(self.header.functions["rln_classify"][2]) == 6 else []
        self.call("rln_classify", key, name, *extra, 0, size)
        self.call("rln_editorconfig", key, name)
        self.record(f"rln_is_generated {key}", self.lib.rln_is_generated(self.session, name.encode()))
        self.called["rln_is_generated"] = self.called.get("rln_is_generated", 0) + 1
        found = self.call("rln_diagnostics", key, name, None)
        self.call("rln_semantic_tokens", key, name, None, 0, size)
        self.call("rln_code_lens", key, name, None)
        self.call("rln_code_lens_places", key, name, None)
        self.call("rln_format_document", key, name, None)
        self.call("rln_format_range", key, name, None, size // 3, size // 2)
        self.call("rln_inlay_hints", key, name, None, 0, size, self.lib.rln_inlay_default_options())
        self.call("rln_block_structure", key, name, None, True)
        for item in (found or {}).get("items", [])[:3]:
            self.call("rln_code_actions", f"{key} {item['start']}", name, None, item["start"], item["start"])
            self.call("rln_fix_all", f"{key} {item['code']}", name, None, item["code"], 0)
        words = [m for m in re.finditer(r"[A-Za-z_]\w*", text)]
        for hit in list(LIBRARY.finditer(text))[:2]:
            self.position(key, name, text, len(text[:hit.start()].encode("utf-16-le")) // 2 + 1, hit.group())
        for word in sorted(self.random.sample(words, min(self.args.places, len(words))), key=lambda m: m.start()):
            at = len(text[:word.start()].encode("utf-16-le")) // 2 + (len(word.group()) > 1)
            self.position(key, name, text, at, word.group())
        for mark in "{(;":
            hit = text.find(mark, len(text) // 2)
            if hit >= 0:
                at = len(text[:hit].encode("utf-16-le")) // 2
                self.call("rln_brace_match", f"{key} {at}", name, None, at)
                self.call("rln_format_on_type", f"{key} {at}", name, None, at + 1, ord(mark))
                self.call("rln_indentation_for_new_line", f"{key} {at}", name, None, at + 1)
                self.call("rln_completion_trigger", f"{key} {at}", text[:hit + 1], at + 1, ord(mark))
        dot = re.compile(r"\w\.\w").search(text, max(0, text.find(") {"), text.find(")\n    {"), len(text) // 2))
        if dot:
            at = len(text[:dot.start() + 2].encode("utf-16-le")) // 2
            self.call("rln_completions", f"{key} {at}", name, None, at)
            found = self.call("rln_completions_ex", f"{key} {at}", name, None, at)
            for item in (found or {}).get("items", [])[:3]:
                self.call("rln_completion_description", f"{key} {at} {item['label']}", name, None, at, item["label"])
        body = re.search(r"\n([ \t]*)(public|internal|private) ", text)
        if body:
            at = body.start(2)
            typed = text[:at] + "///" + "\n" + body.group(1) + text[at:]
            place = len(typed[:at + 3].encode("utf-16-le")) // 2
            self.call("rln_doc_comment_on_typed", key, name, typed, place)
            self.call("rln_doc_comment_on_enter", key, name, typed, place)
            self.call("rln_insert_doc_comment", key, name, None, len(text[:at].encode("utf-16-le")) // 2 + 1)
        self.call("rln_toggle_line_comment", key, name, None, size // 3, size // 2)
        self.call("rln_toggle_block_comment", key, name, None, size // 3, size // 3 + 9)

    def position(self, key, name, text, at, word):
        key = f"{key} {at}"
        for function in ("rln_definition_in", "rln_references", "rln_describe", "rln_signatures", "rln_documentation",
                         "rln_highlights", "rln_references_detailed", "rln_prepare_rename", "rln_type_definition",
                         "rln_bases", "rln_implementations_in", "rln_quick_info", "rln_signature_info"):
            self.call(function, key, name, None, at)
        self.call("rln_definition", key, name, at)
        self.call("rln_implementations", key, name, at)
        self.call("rln_selection_ranges", key, name, None, at, at)
        self.call("rln_derived_types", key, name, None, at, True)
        self.call("rln_rename", key, name, None, at, "RenamedByTest", 15)
        self.call("rln_rename", key + " bad", name, None, at, "1x", 0)
        self.call("rln_code_actions", key, name, None, at, at)
        for question, answers in (("rln_call_hierarchy", ("rln_incoming_calls", "rln_outgoing_calls")),
                                  ("rln_type_hierarchy", ("rln_supertypes", "rln_subtypes"))):
            found = self.call(question, key, name, None, at)
            for item in (found or {}).get("items", [])[:1]:
                for answer in answers:
                    self.call(answer, f"{key} {item['key']}", item["key"])
        members = {}
        for kind in range(5):
            members[kind] = self.call("rln_dialog_members", f"{key} {kind}", name, None, at, kind) or {}
        picked = {kind: [m["name"] for m in found.get("members", [])][:2] for kind, found in members.items()}
        choice = self.header.structs["RlnMemberChoice"]
        choices = lambda kind: (choice * max(1, len(picked[kind])))(  # noqa: E731
            *[choice(member.encode(), 0) for member in picked[kind]])
        self.call("rln_extract_interface", key, name, None, at, "IExtracted", self.names(*picked[0]), len(picked[0]), 1)
        self.call("rln_extract_base_class", key, name, None, at, "ExtractedBase", choices(1), len(picked[1]), 0)
        target = (members[2].get("destinations") or "").split("\n")[0]
        self.call("rln_pull_members_up", key, name, None, at, target, choices(2), len(picked[2]))
        self.call("rln_generate_overrides", key, name, None, at, self.names(*picked[3]), len(picked[3]))
        self.call("rln_move_static_members", key, name, None, at, "MovedMembers", self.names(*picked[4]), len(picked[4]), 1)
        param = self.header.structs["RlnChangeParam"]
        info = param(-1, b"int", b"added", b"5", b"7")
        self.call("rln_change_signature", key, name, None, at, C.byref(info), 1)

    def filtering(self):
        names = ["GetTypeDefinition", "gtd", "Get", "ToString", "Target", "Gtd", "_getTheData"]
        for typed in ("", "GTD", "gt", "tos", "zz"):
            self.call("rln_completion_filter", typed, self.names(*names), len(names), typed)

    def assemblies(self, chosen):
        """The text of an assembly, and the body of one of its methods."""
        found = None
        for key, text in list(self.answers.items()):
            hit = key.startswith("rln_definition_in") and re.search(r'"path": "([^"]+\.dll)"', text)
            if hit:
                found = hit.group(1).replace("\\\\", "\\").replace("<ROOT>", str(self.root))
                break
        self.call("rln_assembly_text", "nowhere", str(self.root / "No.dll"))
        if not found:
            self.record("no assembly", [])
            return
        text = self.call("rln_assembly_text", pathlib.PurePath(found).name, found,
                         keep=lambda value: [len(value), hashlib.sha1(value.encode()).hexdigest()])
        lines = (text or "").split("\n")
        tokens = []
        for line in range(0, len(lines), max(1, len(lines) // 200)):
            tokens.append(self.lib.rln_assembly_token_at_line(self.session, found.encode(), line))
        self.called["rln_assembly_token_at_line"] = len(tokens)
        self.record("rln_assembly_token_at_line", tokens)
        for token in [token for token in tokens if token >> 24 == 6][:12]:
            self.call("rln_method_body", f"{token:x}", found, token)
        del chosen

    def hot(self, paths, count, chosen):
        """Without Unity and its tools these say why they cannot; what they say is compared."""
        saved = self.names(str(chosen[0]))
        for name, arguments in (("rln_hot_save", (saved, 1, paths, count)), ("rln_hot_base_text", (saved,)),
                                ("rln_hot_rebuild", (paths, count))):
            self.call(name, "without a start", *arguments)
        self.call("rln_hot_start", "no tools", str(self.root / "tools"), paths, count)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--lib", required=True)
    parser.add_argument("--header", required=True)
    parser.add_argument("--root", required=True)
    parser.add_argument("--cache", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--seed", type=int, default=3)
    parser.add_argument("--files", type=int, default=12)
    parser.add_argument("--places", type=int, default=8)
    args = parser.parse_args()
    dump = Dump(args)
    try:
        dump.run()
    finally:
        never = sorted(name for name in dump.header.functions if name not in dump.called and not name.endswith("_free"))
        pathlib.Path(args.out).write_text(
            json.dumps({"answers": dump.answers, "called": dump.called, "never": never,
                        "notes": getattr(dump, "notes", {})}, indent=1, ensure_ascii=False), "utf-8")
        print(len(dump.answers), "answers,", len(dump.called), "functions called, never:", never,
              getattr(dump, "notes", {}), flush=True)


if __name__ == "__main__":
    main()
