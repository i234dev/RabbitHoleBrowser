# Live HTMLCollections

`getElementsByClassName`, `getElementsByTagName`, `getElementsByTagNameNS`
(Document and Element) and `Element.children` return live HTMLCollections
(`crates/script/src/node.rs`: `live_html_collection`, `refresh_collection`).

## Mechanism

The collection object stores its query (root node, class list / qualified
name / namespace + local name / children) and the stamp it was last evaluated
at: the document epoch (`Document::epoch`, bumped by every tree and attribute
mutation, in connected and detached subtrees alike) plus, for `children`, the
parser snapshot cursor. When `length`, `item()`, `namedItem()` or any
Array.prototype-based iteration (`for...of`, spread, `forEach`, `entries`,
`Array.from`) reads the collection and the stamp is out of date, the list is
recomputed and the indexed and named own properties are rewritten in place.
With no DOM change in between the cost is one epoch comparison.

## Limitations

- Direct `collection[i]` and `collection.name` reads are ordinary own-property
  reads. After a DOM change they return the state of the last refresh until
  `length`, `item()`, `namedItem()` or an iteration is used. Code of the form
  `while (c.length) c[0].remove()` is correct; `c[0]` alone after a mutation
  is not. The JS engine's indexed host hook (`IndexedHostHook`) has no access to
  the realm, so it cannot create node wrappers during a read.
- Repeated calls with the same arguments return distinct objects, except
  `document.getElementsByName` (a NodeList, live in the same way), which
  keeps the lists of up to 64 names per document.
- `options`, `rows` and similar collections are still snapshots.
- A document whose Document object is replaced (`document.open`) restarts its
  epoch counter; a collection created before that is not guaranteed to refresh.
