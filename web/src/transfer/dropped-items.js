// Turns dropped files and folders into a flat list of upload items.
//
// An upload item is one file or one empty folder: { file, isDir, name, relPath, root,
// inFolder, size } plus the queue's bookkeeping (`sent` bytes and `state`). `root` is the
// name of the dropped top-level entry the item came from and `inFolder` tells whether that
// entry is a folder. A root is { name, isDir }.

const promised = (call) => new Promise(call);

function uploadItem(fields) {
  return { isDir: false, name: '', ...fields, sent: 0, state: 'pending' };
}

const byteLength = (file) => Number(file.size) || 0;
const under = (parent, name) => (parent ? `${parent}/${name}` : name);

// Directory readers hand out their entries in batches until an empty batch.
async function* childrenOf(directory) {
  const reader = directory.createReader();
  for (;;) {
    const batch = await promised((resolve, reject) => reader.readEntries(resolve, reject));
    if (!batch?.length) return;
    yield* batch;
  }
}

// Yields the items below one entry, depth first. `parent` is the path of the containing
// folder ('' at the top level).
async function* itemsBelow(entry, parent, root, inFolder) {
  if (entry.isFile) {
    const file = await promised((resolve, reject) => entry.file(resolve, reject));
    const name = file.name || entry.name || 'file';
    yield uploadItem({ file, name, relPath: parent ? `${parent}/${entry.name}` : name, root, inFolder, size: byteLength(file) });
    return;
  }
  if (!entry.isDirectory) return;
  const path = under(parent, entry.name);
  const children = [];
  for await (const child of childrenOf(entry)) children.push(child);
  if (children.length === 0) {
    // An empty folder is uploaded as a directory entry so that it exists on the host.
    yield uploadItem({ file: null, isDir: true, name: entry.name || 'folder', relPath: path, root, inFolder: true, size: 0 });
    return;
  }
  for (const child of children) yield* itemsBelow(child, path, root, true);
}

async function fromEntries(entries) {
  const items = [];
  const roots = [];
  for (const entry of entries) {
    const root = { name: entry.name || 'file', isDir: Boolean(entry.isDirectory) };
    roots.push(root);
    try {
      for await (const item of itemsBelow(entry, '', root.name, root.isDir)) items.push(item);
    } catch {
      // An unreadable entry contributes what was read before the failure.
    }
  }
  return { items, roots };
}

// Without entries only files are known; folders show in webkitRelativePath.
function fromFileList(files) {
  const roots = new Map();
  const items = Array.from(files, (file) => {
    const relPath = file.webkitRelativePath || file.name || 'file';
    const cut = relPath.indexOf('/');
    const inFolder = cut > 0;
    const root = inFolder ? relPath.slice(0, cut) : relPath;
    if (!roots.has(root)) roots.set(root, { name: root, isDir: inFolder });
    return uploadItem({ file, relPath, root, inFolder, size: byteLength(file) });
  });
  return { items, roots: [...roots.values()] };
}

/**
 * Walks FileSystemEntry objects (or, without them, the plain File list) and resolves to
 * { items, roots }: the upload items in drop order and the dropped top-level names.
 */
export async function gatherDroppedItems(entries, fallbackFiles) {
  return entries.length > 0 ? fromEntries(entries) : fromFileList(fallbackFiles);
}
