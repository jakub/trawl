import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import { satteri } from '@astrojs/markdown-satteri';
import { releasePins, releasePinsPlugin } from './scripts/release-pins.mjs';

const preview = process.env.TRAWL_DOCS_PREVIEW === '1';
const pins = releasePins(process.env);
const allowedHosts = (process.env.TRAWL_DOCS_ALLOWED_HOSTS || '')
  .split(',').map((host) => host.trim()).filter(Boolean);

export default defineConfig({
  site: 'https://trawl.sh',
  server: { allowedHosts },
  devToolbar: { enabled: false },
  markdown: { processor: satteri({
    mdastPlugins: [releasePinsPlugin(pins)],
  }) },
  integrations: [
    starlight({
      title: 'trawl',
      description: 'Self-hosted log collection and search on one node, backed by Parquet and DuckDB.',
      logo: { src: './src/assets/trawl.png', alt: '' },
      social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/jakub/trawl' }],
      editLink: { baseUrl: 'https://github.com/jakub/trawl/edit/main/docs/' },
      lastUpdated: false,
      customCss: ['./src/styles/docs.css'],
      components: { Banner: './src/components/PreviewBanner.astro' },
      head: preview ? [{ tag: 'meta', attrs: { name: 'robots', content: 'noindex, nofollow' } }] : [],
      sidebar: [
        {
          label: 'Start here',
          items: [
            { slug: 'start/overview', label: 'Introduction' },
            { slug: 'getting-started/first-query', label: 'Quick start' },
            { slug: 'getting-started', label: 'Install Trawl' },
            { slug: 'start/connect', label: 'Connect to a server' },
            { slug: 'start/local-parquet', label: 'Query local Parquet' },
          ],
        },
        {
          label: 'Use Trawl',
          items: [
            { slug: 'use/browser', label: 'Search in the browser' },
            { slug: 'use/query-tutorial', label: 'Build a query' },
            { slug: 'use/cli-tui', label: 'CLI and TUI' },
            { slug: 'use/live-tail', label: 'Watch live events' },
            { slug: 'use/saved-reports', label: 'Saved queries and reports' },
            { slug: 'use/sharing-export', label: 'Share and export' },
            { slug: 'use/investigations', label: 'Investigations' },
            { slug: 'use/agents', label: 'Query with AI agents' },
          ],
        },
        {
          label: 'Deploy',
          collapsed: true,
          items: [
            { slug: 'operate/deployment', label: 'Deployment overview' },
            { slug: 'operate/deploy-debian', label: 'Debian and systemd' },
            { slug: 'operate/deploy-kubernetes', label: 'Kubernetes and Helm' },
            { slug: 'operate/deploy-tarball', label: 'Linux tarball' },
            { slug: 'operate/ingestion', label: 'Collect logs' },
            { slug: 'getting-started/vector-integration', label: 'Vector on Linux' },
          ],
        },
        {
          label: 'Operate',
          collapsed: true,
          items: [
            { slug: 'operate/access', label: 'Access and authentication' },
            { slug: 'operate/health', label: 'Health and troubleshooting' },
            { slug: 'operate/operational-alerts', label: 'Operational alerts' },
            { slug: 'operate/catalog', label: 'Field catalog and repin' },
            { slug: 'operate/retention', label: 'Storage and retention' },
            { slug: 'operate/backup-restore', label: 'Backup and restore' },
            { slug: 'reference/crash-dumps', label: 'Crash dumps' },
          ],
        },
        {
          label: 'Reference',
          collapsed: true,
          items: [
            { slug: 'reference/dsl', label: 'Query language (DSL)' },
            { slug: 'reference/cli', label: 'CLI' },
            { slug: 'reference/web-ui', label: 'Web UI' },
            {
              label: 'HTTP API',
              collapsed: true,
              items: [
                { slug: 'reference/api', label: 'Overview and conventions' },
                { slug: 'reference/api/query-ingest', label: 'Query, stream, and ingest' },
                { slug: 'reference/api/captures', label: 'Captured results' },
                { slug: 'reference/api/investigations', label: 'Investigations' },
                { slug: 'reference/api/schema', label: 'Schema and repin' },
                { slug: 'reference/api/reports', label: 'Saved queries and runs' },
                { slug: 'reference/api/operations', label: 'Health, info, and metrics' },
              ],
            },
            { slug: 'reference/mcp', label: 'MCP server' },
            { slug: 'reference/configuration', label: 'Configuration' },
            { slug: 'reference/events', label: 'Events and repairs' },
          ],
        },
        {
          label: 'Architecture',
          collapsed: true,
          items: [
            { slug: 'architecture/overview', label: 'System overview' },
            { slug: 'architecture/data-flow', label: 'Ingest and storage' },
            { slug: 'architecture/catalog', label: 'Field catalog' },
            { slug: 'architecture/query-execution', label: 'Query execution' },
            { slug: 'architecture/recovery', label: 'Crash recovery' },
            { slug: 'architecture/reports-telemetry', label: 'Scheduled reports and telemetry' },
          ],
        },
        {
          label: 'Contribute',
          collapsed: true,
          items: [
            { slug: 'getting-started/development', label: 'Local development' },
            { slug: 'contribute/source-map', label: 'Source map' },
            { slug: 'contribute/testing', label: 'Testing' },
            { slug: 'contribute/experiments', label: 'Experiments' },
            { slug: 'contribute/documentation', label: 'Documentation' },
          ],
        },
      ],
      favicon: '/favicon.svg',
      credits: false,
    }),
  ],
});
