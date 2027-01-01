# The README's diagrams, as a recipe

`assets/architecture-*.svg` and `assets/search-*.svg` are **output**. Edit the
JSON beside this file and draw them again with
[archify](https://github.com/tt-a1i/archify) (Apache-2.0), which needs Node and
nothing else. It is not part of this repository and no build or test runs it.

```sh
git clone --branch v3.5.0 --depth 1 https://github.com/tt-a1i/archify /tmp/archify
for name in architecture search; do
  node /tmp/archify/archify/bin/archify.mjs export-svg architecture \
      tools/diagrams/$name.json assets/$name --theme both --quality showcase
done
```

Each picture is written twice, for a light and a dark page. The fonts are inside
the file, with their notices, which is most of its 220 KB.

`search.json` draws the order of the steps in `Store::search_limited`, in
`src/store/search.rs`. A change to that order is a change to this file. Two
things are left out to keep it readable: a query that is a stored topic key is
answered by that key first, and any step that finds rows ends the search, while
only the first and the last are drawn reaching the page.
