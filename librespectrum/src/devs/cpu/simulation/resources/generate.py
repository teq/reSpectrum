#!/usr/bin/env python3
"""Generate nets.csv and transistors.csv from the Z80Explorer resource/chip data.

Inputs (in this same directory):
    nodenames.js  - net name -> net number map, with comments
    transdefs.js  - transistor list (name, gate, c1, c2, geometry, path, pullup-flag)
    segdefs.js    - wire segment list; layer '+' marks a net's permanent pullup

Outputs:
    nets.csv        - header + rows: net_id,name,has_pullup,comment
                      group comments become "# ..." lines
    transistors.csv - header + rows: name,gate,c1,c2  (32 pullup-transistors dropped)

Rules verified against ClassNetlist::loadTransdefs / loadPullups:
    * a transistor row whose flattened field [13] == "true" is a legacy pull-up and is skipped
    * a segdefs segment with layer '+' means that net (segment number == net number) has a pullup
"""

import re
import os

DIR = os.path.dirname(os.path.abspath(__file__))


def read(name):
    with open(os.path.join(DIR, name), "r", encoding="utf-8") as f:
        return f.read()


def parse_nodenames(text):
    nets = []        # list of dict(name, net, comment)
    groups = []      # list of (index, text) — group comment placed before nets[index]
    pending_group = None
    net_re = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*:\s*(\d+)\s*,?\s*(?://\s*(.*))?$")
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("//"):
            body = line.lstrip("/").strip()
            if body:
                pending_group = body
            continue
        if line.startswith(("/*", "*", "*/")):
            continue
        m = net_re.match(line)
        if not m:
            continue
        if pending_group is not None:
            groups.append((len(nets), pending_group))
            pending_group = None
        nets.append({"name": m.group(1), "net": int(m.group(2)), "comment": (m.group(3) or "").strip()})
    return nets, groups


def parse_pullups(text):
    pullups = set()
    re_seg = re.compile(r"^\s*\[\s*(\d+)\s*,\s*'([+-])'")
    for raw in text.splitlines():
        m = re_seg.match(raw)
        if not m:
            continue
        if m.group(2) == "+":
            pullups.add(int(m.group(1)))
    return pullups


def parse_transistors(text):
    trans = []      # list of dict(name, gate, c1, c2)
    pullup_count = 0
    for raw in text.splitlines():
        line = raw.strip()
        if not line.startswith("["):
            continue
        inner = re.sub(r"^\s*\[\s*", "", line)
        inner = re.sub(r"\s*\]\s*,?\s*$", "", inner)
        inner = inner.replace("[", " ").replace("]", " ")
        fields = [f.strip() for f in inner.split(",")]
        # The source rows have a trailing comma (e.g. "...false,]" -> "...false ,")
        # which yields a single empty tail field; drop it.
        if fields and fields[-1] == "":
            fields.pop()
        if len(fields) != 14:
            raise ValueError("Unexpected field count %d: %s" % (len(fields), line))
        if fields[13] == "true":
            pullup_count += 1
            continue
        trans.append({
            "id": int(fields[0].strip("'").lstrip("t")),
            "gate": int(fields[1]),
            "c1": int(fields[2]),
            "c2": int(fields[3]),
        })
    return trans, pullup_count


def escape_csv(cell):
    s = str(cell)
    if re.search(r'[",\r\n]', s):
        return '"' + s.replace('"', '""') + '"'
    return s


def main():
    named_nets, groups = parse_nodenames(read("nodenames.js"))
    pullups = parse_pullups(read("segdefs.js"))
    trans, pullup_count = parse_transistors(read("transdefs.js"))

    # Build the complete set of nets: the union of every net referenced by a
    # transistor terminal/gate, plus the special rails vss/vcc/clk.
    all_net_ids = {1, 2, 3}
    for t in trans:
        all_net_ids.add(t["gate"])
        all_net_ids.add(t["c1"])
        all_net_ids.add(t["c2"])

    # net ids that got a named row (so we can emit the unnamed remainder after)
    named_ids = set()

    net_lines = ["# net_id,has_pullup,name,comment"]
    # Emit named nets in nodenames.js source order, with group comments at their
    # original positions (group order depends on this ordering).
    group_idx = 0
    for i, net in enumerate(named_nets):
        while group_idx < len(groups) and groups[group_idx][0] == i:
            net_lines.append("")
            net_lines.append("# " + groups[group_idx][1])
            group_idx += 1
        named_ids.add(net["net"])
        has_pullup = "true" if net["net"] in pullups else "false"
        net_lines.append("%d,%s,%s,%s" % (net["net"], has_pullup, net["name"], escape_csv(net["comment"])))
    while group_idx < len(groups):
        net_lines.append("")
        net_lines.append("# " + groups[group_idx][1])
        group_idx += 1

    # Emit remaining (unnamed) nets in id order after the named block, prefixed
    # by their own group comment.
    unnamed = sorted(all_net_ids - named_ids)
    if unnamed:
        net_lines.append("")
        net_lines.append("# Unnamed nets")
        for net_id in unnamed:
            has_pullup = "true" if net_id in pullups else "false"
            net_lines.append("%d,%s,," % (net_id, has_pullup))

    trans_lines = ["# id,gate,c1,c2"]
    for t in trans:
        trans_lines.append("%d,%d,%d,%d" % (t["id"], t["gate"], t["c1"], t["c2"]))

    with open(os.path.join(DIR, "nets.csv"), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(net_lines) + "\n")
    with open(os.path.join(DIR, "transistors.csv"), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(trans_lines) + "\n")

    named = len(named_ids)
    print("nets.csv: %d total nets (%d named, %d unnamed), %d pullups" %
          (len(all_net_ids), named, len(all_net_ids) - named, len(pullups)))
    print("transistors.csv: %d transistors (%d pullup-transistors dropped)" % (len(trans), pullup_count))


if __name__ == "__main__":
    main()
