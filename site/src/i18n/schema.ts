export interface QuickInstallTab {
  id: 'unix' | 'windows' | 'update';
  label: string;
  command: string;
}

export interface FeatureItem {
  title: string;
  summary: string;
  docSlug: string;
  docLabel: string;
  secondarySlug?: string;
  secondaryLabel?: string;
}

export interface QuickstartStep {
  step: string;
  title: string;
  description: string;
  code?: string;
}

export interface DocGroup {
  title: string;
  items: {
    label: string;
    slug: string;
  }[];
}

export interface SiteDictionary {
  meta: {
    title: string;
    description: string;
    ogTitle: string;
  };
  nav: {
    interfaces: string;
    features: string;
    quickstart: string;
    docs: string;
    github: string;
    themeToggle: string;
    languageLabel: string;
  };
  hero: {
    headline: string;
    description: string;
    primaryCta: string;
    secondaryCta: string;
    quickInstallLabel: string;
    copy: string;
    copied: string;
    installHint: string;
    installDocLabel: string;
    installTabs: QuickInstallTab[];
  };
  showcase: {
    title: string;
    subtitle: string;
    tabs: {
      web: { label: string; command: string; alt: string; caption: string; docLabel: string };
      tui: { label: string; command: string; alt: string; caption: string; docLabel: string };
    };
  };
  features: {
    title: string;
    subtitle: string;
    items: FeatureItem[];
  };
  quickstart: {
    title: string;
    subtitle: string;
    steps: QuickstartStep[];
    guideLink: string;
    releaseLink: string;
  };
  docsDirectory: {
    title: string;
    allDocsCta: string;
    groups: DocGroup[];
  };
  footer: {
    tagline: string;
    gettingStarted: string;
    docs: string;
    releases: string;
    github: string;
  };
  notFound: {
    code: string;
    title: string;
    description: string;
    backHome: string;
    openDocs: string;
  };
}
