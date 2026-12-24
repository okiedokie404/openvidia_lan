export type NavItem = {
  /** anchor id in the page */
  id: string
  label: string
  /** position in the reference, shared with the section heading */
  num: string
}

export type NavGroup = {
  title: string
  items: NavItem[]
}

export const nav: NavGroup[] = [
  {
    title: 'How it runs',
    items: [
      { id: 'how', label: 'How it works', num: '01' },
      { id: 'rotation', label: 'Rotation and timeouts', num: '02' },
      { id: 'thinking', label: 'Thinking and effort', num: '03' },
      { id: 'fallback', label: 'Provider fallback', num: '04' },
    ],
  },
  {
    title: 'Use it',
    items: [
      { id: 'dashboard', label: 'Dashboard', num: '05' },
      { id: 'api', label: 'API', num: '06' },
      { id: 'plugins', label: 'Plugins', num: '07' },
    ],
  },
  {
    title: 'Build and run',
    items: [
      { id: 'workspace', label: 'Workspace', num: '08' },
      { id: 'rollback', label: 'Rollback', num: '09' },
      { id: 'security', label: 'Security and license', num: '10' },
    ],
  },
]

export type NavLink = { label: string; href: string }

export const links: NavLink[] = [
  { label: 'Repository', href: 'https://github.com/okiedokie404/openvidia_lan' },
  { label: 'Releases', href: 'https://github.com/okiedokie404/openvidia_lan/releases' },
  { label: 'Plugins', href: 'https://github.com/okiedokie404/openvidia_lan/tree/main/plugins' },
  { label: 'Documentation', href: 'https://github.com/okiedokie404/openvidia_lan/tree/main/docs' },
  { label: 'Security policy', href: 'https://github.com/okiedokie404/openvidia_lan/blob/main/SECURITY.md' },
]

export const REPO = 'https://github.com/okiedokie404/openvidia_lan'
export const DOCS = `${REPO}/tree/main/docs`
