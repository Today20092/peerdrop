import {
  Ban,
  BookmarkCheck,
  CircleCheckBig,
  FileCheck2,
  Fingerprint,
  FolderTree,
  Lock,
  PackageCheck,
  Pause,
  Route,
  ShieldCheck,
  Ticket,
  ArrowDownToLine,
  Repeat2,
  ReceiptText,
  KeyRound,
  Image,
  Minimize2,
  FileSymlink,
  Recycle,
  Globe,
  type LucideIcon,
} from "lucide-react"

/** Keyed by the titles in data/capabilities.ts. */
export const guaranteeIcons: Record<string, LucideIcon> = {
  "Both peers prove who they are": Fingerprint,
  "Encrypted on every path": Lock,
  "Every saved byte is checked": FileCheck2,
  "You choose the route before dialling": Route,
  "Fail closed": Ban,
  "Truthful results": CircleCheckBig,
}

/** Keyed by the names in data/capabilities.ts. */
export const capabilityIcons: Record<string, LucideIcon> = {
  "The baseline": PackageCheck,
  "Many transfers, one connection": Repeat2,
  "Pause and cancel items": Pause,
  "Verified ranges": BookmarkCheck,
  "Large folders": FolderTree,
  "Limited access links": Ticket,
  "Fetch from a share": ArrowDownToLine,
  "Lost receipts": ReceiptText,
  "Spoken codes and pairing": KeyRound,
  Compression: Minimize2,
  Previews: Image,
  "File modes and links": FileSymlink,
  "Reuse what was sent before": Recycle,
  "Direct from a browser": Globe,
}

export const fallbackIcon: LucideIcon = ShieldCheck
