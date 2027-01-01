import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import tailwindcss from '@tailwindcss/vite';
import { STARLIGHT_LOCALES } from './src/i18n/config.ts';

export default defineConfig({
  site: 'https://moc.harnes.si',
  integrations: [
    starlight({
      title: 'moc',
      description: '本地运行的 AI 编码助手，带终端与浏览器两套界面。',
      favicon: '/favicon.ico',
      disable404Route: true,
      defaultLocale: 'root',
      locales: STARLIGHT_LOCALES,
      social: [
        {
          icon: 'github',
          label: 'GitHub',
          href: 'https://github.com/juzi5201314/moc',
        },
      ],
      head: [
        {
          tag: 'link',
          attrs: {
            rel: 'icon',
            type: 'image/svg+xml',
            href: '/favicon.svg',
          },
        },
        {
          tag: 'meta',
          attrs: {
            property: 'og:image',
            content: 'https://moc.harnes.si/assets/social-preview.png',
          },
        },
        {
          tag: 'meta',
          attrs: {
            name: 'twitter:card',
            content: 'summary_large_image',
          },
        },
      ],
      customCss: ['./src/styles/starlight.css'],
      components: {
        SiteTitle: './src/components/starlight/SiteTitle.astro',
        EditLink: './src/components/starlight/EditLink.astro',
      },
      sidebar: [
        {
          label: '开始使用',
          items: [
            { label: '文档总览', slug: 'docs' },
            { label: '快速上手', slug: 'docs/getting-started' },
            { label: '下载与发布', slug: 'docs/release' },
          ],
        },
        {
          label: '界面与入口',
          items: [
            { label: '终端界面（TUI）', slug: 'docs/tui' },
            { label: '浏览器界面（WebUI）', slug: 'docs/web' },
            { label: 'ACP 接入', slug: 'docs/acp' },
          ],
        },
        {
          label: '功能与工作流',
          items: [
            { label: '计划审查', slug: 'docs/plan-review' },
            { label: 'Fusion 双模型', slug: 'docs/fusion' },
            { label: 'Boost 接力', slug: 'docs/boost' },
            { label: '蜂群协作', slug: 'docs/swarm' },
            { label: 'Turbo 并行验收', slug: 'docs/turbo' },
            { label: 'Git 工作树', slug: 'docs/worktree' },
            { label: '浏览器协作', slug: 'docs/browser' },
          ],
        },
        {
          label: '配置与控制',
          items: [
            { label: '沙盒与权限', slug: 'docs/sandbox' },
            { label: '命令资源限制', slug: 'docs/limits' },
            { label: '上下文压缩', slug: 'docs/compaction' },
            { label: '本地插件', slug: 'docs/plugins' },
            { label: 'API 参数与并发', slug: 'docs/api-parameters' },
            { label: '图片、生图与音视频', slug: 'docs/images' },
            { label: '错误、重试与代理', slug: 'docs/http-errors' },
          ],
        },
        {
          label: '评测与开发',
          items: [
            { label: '上下文压缩测评', slug: 'docs/compaction-lab' },
            { label: 'Agent 效果评测', slug: 'docs/agent-lab' },
          ],
        },
      ],
    }),
  ],
  vite: {
    plugins: [tailwindcss()],
  },
});
