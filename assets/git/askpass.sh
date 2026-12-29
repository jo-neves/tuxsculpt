#!/bin/sh
# Answers ssh-keygen with the next line of the standard input, so that the passphrase isn't in the
# arguments of a program, where everyone can see it.
IFS= read -r line && printf '%s\n' "$line"
