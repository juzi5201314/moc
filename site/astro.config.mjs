import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import tailwindcss from '@tailwindcss/vite';
import { STARLIGHT_LOCALES } from './src/i18n/config.ts';

export default defineConfig({
  site: 'https://moc.harnes.si',
  integrations: [
    starlight({
      title: 'moc',
      description: '本地运行的 AI 编码助手，以终端界面（TUI）与浏览器界面（WebUI）为核心前端。',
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
          ],
        },
        {
          label: '双端界面',
          items: [
            { label: '终端界面（TUI）', slug: 'docs/tui' },
            { label: '浏览器界面（WebUI）', slug: 'docs/web' },
          ],
        },
        {
          label: 'moc 独有工作流',
          items: [
            { label: 'Fusion 双模型分工', slug: 'docs/fusion' },
            { label: '独立计划审查', slug: 'docs/plan-review' },
            { label: 'Boost 接力（/boost）', slug: 'docs/boost' },
            { label: '蜂群协作（/swarm）', slug: 'docs/swarm' },
            { label: '受管 Git Worktree（/worktree）', slug: 'docs/worktree' },
            { label: '浏览器协作与侧栏', slug: 'docs/browser' },
          ],
        },
        {
          label: '控制、压缩与扩展',
          items: [
            { label: '沙盒与路径权限', slug: 'docs/sandbox' },
            { label: '命令资源限制与后台任务', slug: 'docs/limits' },
            { label: '上下文压缩', slug: 'docs/compaction' },
            { label: '本地插件系统', slug: 'docs/plugins' },
          ],
        },
        {
          label: '模型接入与排错',
          items: [
            { label: 'API 请求参数与运行并发', slug: 'docs/api-parameters' },
            { label: '图片与音视频输入', slug: 'docs/images' },
            { label: '上游错误与自动重试', slug: 'docs/http-errors' },
          ],
        },
        {
          label: '维护、评测与边缘接入',
          items: [
            { label: '下载、通道与发布流程', slug: 'docs/release' },
            { label: '上下文压缩测评', slug: 'docs/compaction-lab' },
            { label: 'ACP 协议服务（非主要目标）', slug: 'docs/acp' },
          ],
        },
      ],
    }),
  ],
  vite: {
    plugins: [tailwindcss()],
  },
});
