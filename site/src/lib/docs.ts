import type { CollectionEntry } from 'astro:content';

export type DocEntry = CollectionEntry<'docs'>;

export interface DocMeta {
  entry: DocEntry;
  version: string;
  slug: string;
  href: string;
  githubUrl: string;
}

export interface DocSection {
  name: string;
  items: DocMeta[];
}

const GITHUB_DOCS_BASE = 'https://github.com/Carbocode/AssetCraft/blob/main/site/src/content/docs';

export function parseDocEntry(entry: DocEntry, base: string): DocMeta {
  // Astro 5's glob loader strips dots from directory names in `entry.id` (e.g. "v040/..."),
  // so always take the canonical dotted version from frontmatter (`entry.data.version`).
  const cleanId = entry.id.replace(/\.md$/i, '');
  const slashIdx = cleanId.indexOf('/');
  const version = entry.data.version;
  const slug = slashIdx === -1 ? cleanId : cleanId.slice(slashIdx + 1);
  const normalizedBase = base.replace(/\/$/, '');
  return {
    entry,
    version,
    slug,
    href: `${normalizedBase}/docs/${version}/${slug}/`,
    githubUrl: `${GITHUB_DOCS_BASE}/${version}/${slug}.md`,
  };
}

export function groupDocsBySection(entries: DocEntry[], version: string, base: string): DocSection[] {
  const docs = entries
    .map((entry) => parseDocEntry(entry, base))
    .filter((doc) => doc.version === version)
    .sort((a, b) => a.entry.data.order - b.entry.data.order);

  const sections: DocSection[] = [];
  const byName = new Map<string, DocSection>();
  for (const doc of docs) {
    const name = doc.entry.data.section;
    let sec = byName.get(name);
    if (!sec) {
      sec = { name, items: [] };
      byName.set(name, sec);
      sections.push(sec);
    }
    sec.items.push(doc);
  }
  return sections;
}

export function orderedDocsForVersion(entries: DocEntry[], version: string, base: string): DocMeta[] {
  return entries
    .map((entry) => parseDocEntry(entry, base))
    .filter((doc) => doc.version === version)
    .sort((a, b) => a.entry.data.order - b.entry.data.order);
}
