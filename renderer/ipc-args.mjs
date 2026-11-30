// Arguments for Rust's call(channel, args). Trailing omitted arguments are
// dropped rather than sent as null: Rust tells "not given" from an explicit
// null (updateFolder(id, name) keeps the folder where it is; null moves it to
// the top level), as Electron's structured clone did. An omitted argument
// before a given one has no such meaning and is sent as null.
export function ipcArgs(args) {
  const list = [...args];
  while (list.length && list.at(-1) === undefined) list.pop();
  return list.map(value => value === undefined ? null : value);
}
