"""Release gate: the exe must start on CPUs without AVX (e.g. Intel Pentium G3260).

1.5.0-1.5.3 crashed at start-up on such PCs (0xC000001D, illegal instruction):
the statically linked ONNX Runtime was compiled for AVX, and the C++ static
initialisers, which run before main(), already used AVX. Code that is only
reached after a CPU check (memcpy/memcmp/SHA kernels...) may use AVX; code that
runs unconditionally at start-up may not.

This finds the MSVC thread-safe static-initialiser pattern

    cmp dword ptr [rip + guard], -1     ; _Init_thread_header handshake
    jne ...
    <AVX instruction>                    ; <- would crash on a non-AVX CPU

and fails when any exists. (`cmp <register>, -1` loops such as AVX2 memcmp,
which are CPU-dispatched, do not match.)

    python tests/cpu_compat_check.py dist/Doc2Excel.exe
"""
from __future__ import annotations

import sys

import capstone
import pefile


def startup_avx_sites(path: str) -> list[int]:
    pe = pefile.PE(path, fast_load=True)
    sites = []
    md = capstone.Cs(capstone.CS_ARCH_X86, capstone.CS_MODE_64)
    md.skipdata = True
    for sec in pe.sections:
        if not sec.Characteristics & 0x20000000:  # IMAGE_SCN_MEM_EXECUTE
            continue
        data, base = sec.get_data(), sec.VirtualAddress
        hist: list[tuple[str, str]] = []
        for addr, size, mnem, ops in md.disasm_lite(data, base):
            b0 = data[addr - base]
            if (mnem.startswith("v") and b0 in (0xC4, 0xC5, 0x62)
                    and any(m == "cmp" and o.startswith("dword ptr [rip") and o.endswith(", -1")
                            for m, o in hist[-3:])):
                sites.append(addr)
            hist.append((mnem, ops))
            if len(hist) > 4:
                hist.pop(0)
    return sites


def main() -> int:
    bad = 0
    for path in sys.argv[1:]:
        sites = startup_avx_sites(path)
        if sites:
            bad += 1
            print(f"FAIL  {path}: {len(sites)} AVX instruction(s) in C++ start-up code "
                  f"(first at RVA {sites[0]:#x}); it would crash on CPUs without AVX")
        else:
            print(f"PASS  {path}: no AVX in start-up code (runs on CPUs without AVX)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
