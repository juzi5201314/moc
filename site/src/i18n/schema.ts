export interface QuickInstallTab {
  id: 'unix' | 'windows' | 'update';
  label: string;
  command: string;
  sourceNote: string;
}

export interface FeatureItem {
  tag: string;
  title: string;
  summary: string;
  caveat: string;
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
  note?: string;
}

export interface DocGroup {
  title: string;
  items: {
    label: string;
    slug: string;
    summary: string;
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
    eyebrow: string;
    headline: string;
    description: string;
    primaryCta: string;
    secondaryCta: string;
    quickInstallLabel: string;
    copy: string;
    copied: string;
    platformNote: string;
    installTabs: QuickInstallTab[];
  };
  showcase: {
    eyebrow: string;
    title: string;
    subtitle: string;
    tabs: {
      tui: { label: string; command: string; caption: string; docLabel: string };
      web: { label: string; command: string; caption: string; docLabel: string };
    };
  };
  baseline: {
    label: string;
    items: string[];
  };
  features: {
    eyebrow: string;
    title: string;
    subtitle: string;
    caveatPrefix: string;
    items: FeatureItem[];
  };
  quickstart: {
    eyebrow: string;
    title: string;
    subtitle: string;
    steps: QuickstartStep[];
    guideLink: string;
    releaseLink: string;
    githubReleasesLink: string;
  };
  docsDirectory: {
    eyebrow: string;
    title: string;
    subtitle: string;
    allDocsCta: string;
    groups: DocGroup[];
  };
  footer: {
    tagline: string;
    gettingStarted: string;
    docs: string;
    installUnix: string;
    installWindows: string;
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
