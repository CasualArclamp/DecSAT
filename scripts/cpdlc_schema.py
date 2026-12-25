#!/usr/bin/env python3
# made by CasualArclamp
"""Make crates/decsat-engine/src/cpdlc_schema.txt from libacars' source.

usage: cpdlc_schema.py LIBACARS/libacars > cpdlc_schema.txt

libacars (https://github.com/szpajder/libacars, MIT) has the FANS-1/A CPDLC
grammar as the C tables asn1c made from its ASN.1. This writes the same
grammar as one line a type, which `cpdlc.rs` reads.
"""
import glob
import os
import re
import sys

src = sys.argv[1]
read = lambda name: open(os.path.join(src, name), encoding="utf-8").read()


def short(name):
    return name.removeprefix("FANS")


# The grammar's names run words together with no fixed rule (`iCAOFacilityName`,
# `atorabove`): split into these.
WORDS = set(
    """a above acars additional adf after aircraft airport airway aloran along altimeter altitude
    altitudes and application approach arrival at atc atis atw available beacon bearing before
    below block both c capacity center channel clearance code com commanded control course
    cource cruise current data dme data decca degree degrees delivery departure descent design
    designation destination detail direction distance doppler downlink duplicate east edct efc
    either element end english equipment error eta feet final fix flight fms free frequency from
    fuel function gnss ground header hf high hold hours icao icing id identification identified
    identifier ils increment indicated inertial information insufficient intercept km large
    latitude leg level light lat lon longitude loran low mach magnetic message meters metric
    minus minutes mode moderate momega mls msg msgs name nav navaid navigation next nm no none
    north not number of off offset omega on one or pa paid parameter pending pd pdc place plus
    point points position predeparture procedure published qfe qnh reference remaining report
    reported reporting required response restriction revision right route rta rtf runway s sat
    seconds selection sequence severe service set side sid souls speed speeds spa spaid ssr
    storage south supplementary table tacan temperature termination text time times timestamp to
    tolerance tower tp4 track transition transponder true turbulence type uhf unit unrecognized
    up uplink valid version vertical vhf vor waypoint west wind winds with b left down rate
    center heading departed value procedures approachs trace angle seq unknown insert
    decca facility status label nil reserved rnav configuration f unexpected invalid
    change sequenc 1 2 3 4 5 6""".split()
)
RENAMED = {"cource": "course", "sequenc": "sequence"}


def key(name):
    """`name` in lower case with an underscore between its words."""
    s = name.lower().replace("-", "").removesuffix("seqof")
    best = {0: []}
    for end in range(1, len(s) + 1):
        ways = [best[i] + [s[i:end]] for i in range(end) if i in best and s[i:end] in WORDS]
        if ways:
            best[end] = min(ways, key=len)
    assert len(s) in best, f"no words for {name}"
    return "_".join(RENAMED.get(w, w) for w in best[len(s)])


# Units: how libacars' formatters scale each whole number.
fmt = read("asn1-format-cpdlc-json.c")
scale = {
    m[1]: (m[2], m[3])
    for m in re.finditer(
        r'(la_asn1_format_\w+)_as_json\) \{\s*'
        r'la_format_INTEGER_with_unit_as_json\(p, "([^"]*)", ([\d.]+)\);',
        fmt,
    )
}
unit = {}
for t, f in re.findall(r"&asn_DEF_(\w+), \.format = (\w+)_as_json", fmt):
    if f in scale:
        unit[t] = scale[f]

print(f"""\
# FANS-1/A CPDLC (RTCA DO-219), one type a line. Made by scripts/cpdlc_schema.py
# from libacars; do not edit.
#
# libacars: Copyright (c) 2018-2026 Tomasz Lemiech, MIT License: permission is
# granted, free of charge, to any person obtaining a copy of this software to
# deal in it without restriction, provided that this copyright notice and
# permission notice are included. It is provided "as is", without warranty of
# any kind.
#
# NAME int LOW HIGH [SCALE [UNIT]]    NAME enum VALUE...    NAME bool
# NAME ia5|digits LOW HIGH (length)   NAME of LOW HIGH TYPE (count)
# NAME seq FIELD[?]:TYPE...           NAME choice FIELD:TYPE...
# NAME is TYPE                        = ELEMENT the message in words""")
for path in sorted(glob.glob(os.path.join(src, "asn1", "FANS*.c"))):
    name = os.path.basename(path)[:-2]
    x = open(path, encoding="utf-8").read()
    pc = re.findall(
        r"asn_per_constraints_t asn_PER_\w+ GCC_NOTUSED = \{\s*"
        r"\{ (\w+),\s*-?\d+,\s*-?\d+,\s*(-?\d+),\s*(-?\d+) \}[^\n]*\n\s*"
        r"\{ (\w+),\s*-?\d+,\s*-?\d+,\s*(-?\d+),\s*(-?\d+) \}",
        x,
    )
    assert len(pc) <= 1 and "APC_EXTENSIBLE" not in x, name
    value = pc[0][1:3] if pc and pc[0][0] == "APC_CONSTRAINED" else None
    size = pc[0][4:6] if pc and pc[0][3] == "APC_CONSTRAINED" else None
    members = []
    block = re.search(r"asn_TYPE_member_t asn_MBR_\w+\[\] = \{\n(.*?)\n\};", x, re.S)
    for m in re.finditer(
        r"\{ ATF_\w+, \d+, .*?&asn_DEF_(\w+),.*?\"([\w-]*)\"\s*\}", block[1] if block else "", re.S
    ):
        assert "memb_" not in m[0], name
        members.append((m[2], short(m[1])))
    base = re.findall(r"td->uper_decoder\s*= asn_DEF_(\w+)\.uper", x)
    kind = base[0] if base else re.findall(r"^\t(\w+)_decode_uper,", x, re.M)[0]
    out = [short(name)]
    if kind == "SEQUENCE":
        oms = re.search(r"asn_MAP_\w+_oms_\w+\[\] = \{([^}]*)\}", x)
        optional = {int(i) for i in oms[1].split(",")} if oms else set()
        out += ["seq"]
        out += [f"{key(n)}{'?' if i in optional else ''}:{t}" for i, (n, t) in enumerate(members)]
    elif kind == "CHOICE":
        assert value == ("0", str(len(members) - 1)) and "to_canonical_order" not in x, name
        out += ["choice"] + [
            # An element is named by its number: `uM117ICAOunitnameFrequency`.
            f"{re.match('[ud]M[0-9]+', n)[0] if name.endswith('ElementId') else key(n)}:{t}"
            for n, t in members
        ]
    elif kind == "SEQUENCE_OF":
        out += ["of", *size, members[0][1]]
    elif kind == "NativeInteger":
        u, k = unit.get(name, ("", "1"))
        out += ["int", *value] + ([k] if k != "1" or u else []) + ([u] if u else [])
    elif kind == "NativeEnumerated":
        names = re.search(r"asn_INTEGER_enum_map_t asn_MAP_\w+\[\] = \{\n(.*?)\n\};", x, re.S)
        pairs = [(int(m[1]), m[2]) for m in re.finditer(r"\{ (\d+),\s*\d+,\s*\"([^\"]+)\"", names[1])]
        assert [v for v, _ in pairs] == list(range(len(pairs))), name
        assert value == ("0", str(len(pairs) - 1)), name
        # These two begin with the letter the flight plan form has for them.
        coded = name in ("FANSCOMNAVEquipmentStatus", "FANSSSREquipmentAvailable")
        out += ["enum"] + [key(n[1:] if coded else n) for _, n in pairs]
    elif kind == "IA5String":
        assert value == ("0", "127"), name
        out += ["ia5", *size]
    elif kind == "NumericString":
        out += ["digits", *size]
    elif kind == "BOOLEAN":
        out += ["bool"]
    else:
        assert kind.startswith("FANS"), (name, kind)
        out += ["is", short(kind)]
    print(" ".join(out))
for m in re.finditer(r"_PR_([ud]M\d+)\w*, \"([^\"]*)\" \}", read("asn1-format-cpdlc-text.c")):
    words = m[2].replace("][", "] [")
    # Its words are a remark on it, not a message with a value.
    if words.endswith("-deleted]"):
        words = f"(deleted: {words[1:].removesuffix('msg-deleted]')})"
    print("=", m[1], words)
