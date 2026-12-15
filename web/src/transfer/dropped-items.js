// Turns dropped files and folders into a flat list of upload items.

async function readDirectory(directory) {
  const reader = directory.createReader();
  const entries = [];
  while (true) {
    const batch = await new Promise((resolve, reject) => reader.readEntries(resolve, reject));
    if (!batch || batch.length === 0) break;
    entries.push(...batch);
  }
  return entries;
}

async function collectEntry(entry, prefix, topLevel, isTopDir, out) {
  if (entry.isFile) {
    const file = await new Promise((resolve, reject) => entry.file(resolve, reject));
    const relPath = prefix ? `${prefix}/${entry.name}` : (file.name || entry.name || 'file');
    out.push({
      isDir: false,
      file,
      name: file.name || entry.name || 'file',
      relPath,
      topLevel,
      isTopDir,
      size: Number(file.size) || 0,
      uploadedBytes: 0,
      status: 'pending',
    });
    return;
  }
  if (entry.isDirectory) {
    const children = await readDirectory(entry);
    const childPrefix = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (children.length === 0) {
      // Empty directories are uploaded as directory entries so they exist on the host.
      out.push({
        isDir: true,
        file: null,
        name: entry.name || 'folder',
        relPath: childPrefix,
        topLevel,
        isTopDir: true,
        size: 0,
        uploadedBytes: 0,
        status: 'pending',
      });
      return;
    }
    for (const child of children) {
      await collectEntry(child, childPrefix, topLevel, true, out);
    }
  }
}

/**
 * Walks FileSystemEntry objects (or, without them, the plain File list) and resolves to
 * { items, topLevelNames }: one item per file or empty folder, with its relative path and the
 * top-level name it came from, plus the dropped top-level names and whether each was a folder.
 */
export async function gatherDroppedItems(entries, fallbackFiles) {
  const items = [];
  const topLevelNames = [];
  if (entries.length > 0) {
    for (const entry of entries) {
      const name = entry.name || 'file';
      const isDir = Boolean(entry.isDirectory);
      topLevelNames.push({ name, isDir });
      try {
        await collectEntry(entry, '', name, isDir, items);
      } catch {}
    }
    return { items, topLevelNames };
  }

  const seenTopLevel = new Set();
  for (const file of fallbackFiles) {
    const relPath = file.webkitRelativePath || file.name || 'file';
    const slash = relPath.indexOf('/');
    const isTopDir = slash > 0;
    const topLevel = isTopDir ? relPath.slice(0, slash) : relPath;
    if (!seenTopLevel.has(topLevel)) {
      seenTopLevel.add(topLevel);
      topLevelNames.push({ name: topLevel, isDir: isTopDir });
    }
    items.push({
      file,
      relPath,
      topLevel,
      isTopDir,
      size: Number(file.size) || 0,
      uploadedBytes: 0,
      status: 'pending',
    });
  }
  return { items, topLevelNames };
}
