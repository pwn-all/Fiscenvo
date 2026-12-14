# Breached passwords

`common.txt` is the blocklist `auth::password_rules` checks (NIST SP 800-63B rev. 4 §3.1.1.2: passwords from previous
breach corpuses). It is derived from `100k-most-used-passwords-NCSC.txt` of SecLists
(https://github.com/danielmiessler/SecLists, MIT licence, Copyright (c) 2018 Daniel Miessler): the 100,000 passwords
the UK National Cyber Security Centre found most often in the Have I Been Pwned breach data.

Only the entries the check can match are kept, lowercased, without duplicates and sorted by byte:

- 12 characters or more (a whole password; shorter ones are refused for their length), and
- 4 characters or more that start and end with a letter and hold none of `0 1 3 4 5 7 @ $` (a base word: what is left of
  a password once the digits and symbols around it are trimmed and `0 1 3 4 5 7 @ $` are read as letters).

To rebuild it from the source list (and drop the `$hex[…]` lines, an encoding artefact of the corpus):

```sh
python3 - <<'PY'
src = [l.rstrip('\r\n').lower() for l in open('100k-most-used-passwords-NCSC.txt', encoding='utf-8', errors='replace')]
keep = {w for w in src if w and not w.startswith('$hex[') and (len(w) >= 12 or (
    len(w) >= 4 and w[0].isalpha() and w[-1].isalpha() and not set(w) & set('0134@5$7')))}
open('common.txt', 'w', encoding='utf-8').write('\n'.join(sorted(keep, key=str.encode)) + '\n')
PY
```
