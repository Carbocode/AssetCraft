import { defineCollection, z } from 'astro:content';
import { glob } from 'astro/loaders';

const docSchema = z.object({
  title: z.string(),
  description: z.string(),
  section: z.string(),
  order: z.number().int(),
  version: z.string(),
});

const docs = defineCollection({
  loader: glob({
    pattern: ['**/*.md', '!**/README.md'],
    base: './src/content/docs',
  }),
  schema: docSchema,
});

const devDocs = defineCollection({
  loader: glob({
    pattern: ['**/*.md', '!**/README.md'],
    base: './src/content/dev-docs',
  }),
  schema: docSchema,
});

export const collections = { docs, devDocs };
