export interface InstallTab {
  id: 'unix' | 'windows' | 'update';
  label: string;
  command: string;
  secondaryLabel?: string;
  secondaryCommand?: string;
  hint: string;
}

export interface FeatureItem {
  tag: string;
  title: string;
  description: string;
  docSlug: string;
  docLabel: string;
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
    features: string;
    interfaces: string;
    install: string;
    docs: string;
    github: string;
    themeToggle: string;
    languageLabel: string;
  };
  hero: {
    eyebrow: string;
    tagline: string;
    headline: string;
    description: string;
    primaryCta: string;
    secondaryCta: string;
    quickInstallLabel: string;
    copy: string;
    copied: string;
    platformNote: string;
  };
  showcase: {
    eyebrow: string;
    title: string;
    subtitle: string;
    tabs: {
      tui: { label: string; command: string; caption: string };
      web: { label: string; command: string; caption: string };
    };
  };
  install: {
    eyebrow: string;
    title: string;
    subtitle: string;
    tabs: InstallTab[];
    releaseLink: string;
    githubReleasesLink: string;
  };
  features: {
    eyebrow: string;
    title: string;
    subtitle: string;
    items: FeatureItem[];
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
