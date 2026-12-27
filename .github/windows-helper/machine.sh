#!/bin/bash
# machine.sh PROGRAM HEX: the program is for this processor (8664 is x64, aa64 is ARM64).
at=$(od -An -tu4 -j60 -N4 "$1" | tr -d ' ')
found=$(od -An -tx2 -j$((at + 4)) -N2 "$1" | tr -d ' ')
echo "$1: $found"
[ "$found" = "$2" ]
