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
            { label: '发布、安装与自更新', slug: 'docs/release' },
          ],
        },
        {
          label: '使用界面',
          items: [
            { label: '终端界面（TUI）', slug: 'docs/tui' },
            { label: '浏览器界面（WebUI）', slug: 'docs/web' },
          ],
        },
        {
          label: '模型与输入',
          items: [
            { label: 'API 请求参数配置', slug: 'docs/api-parameters' },
            { label: 'Fusion 双模型分工', slug: 'docs/fusion' },
            { label: '图片与音视频', slug: 'docs/images' },
            { label: '上游错误与自动重试', slug: 'docs/http-errors' },
          ],
        },
        {
          label: '工作流与协作',
          items: [
            { label: '独立计划审查', slug: 'docs/plan-review' },
            { label: '蜂群协作', slug: 'docs/swarm' },
            { label: '浏览器协作与侧栏', slug: 'docs/browser' },
          ],
        },
        {
          label: '控制与扩展',
          items: [
            { label: '沙盒与路径权限', slug: 'docs/sandbox' },
            { label: '命令资源限制与后台任务', slug: 'docs/limits' },
            { label: '上下文压缩', slug: 'docs/compaction' },
            { label: '上下文压缩测评', slug: 'docs/compaction-lab' },
            { label: '插件系统', slug: 'docs/plugins' },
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
