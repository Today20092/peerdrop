import { MenuIcon } from "lucide-react"

import { Button } from "@/components/ui/button"
import {
  Sheet,
  SheetContent,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
} from "@/components/ui/sheet"
import type { NavItem } from "@/data/site"

export function MobileNav({
  items,
  current,
  repo,
}: {
  items: NavItem[]
  current: string
  repo: string
}) {
  return (
    <Sheet>
      <SheetTrigger
        render={
          <Button
            variant="ghost"
            size="icon"
            className="@min-[77.5rem]:hidden"
            aria-label="Open the menu"
          />
        }
      >
        <MenuIcon />
      </SheetTrigger>
      <SheetContent side="right">
        <SheetHeader>
          <SheetTitle>Menu</SheetTitle>
        </SheetHeader>
        <nav aria-label="Main" className="flex flex-col gap-1 px-4">
          {[
            { label: "Home", href: "/" },
            ...items,
            { label: "Compare", href: "/compare" },
            { label: "Security", href: "/security" },
          ].map((item) => (
            <a
              key={item.href}
              href={item.href}
              aria-current={current === item.href ? "page" : undefined}
              className="rounded-md px-3 py-2.5 text-base font-medium hover:bg-muted aria-[current=page]:text-primary"
            >
              {item.label}
            </a>
          ))}
          <a
            href={repo}
            className="rounded-md px-3 py-2.5 text-base font-medium hover:bg-muted"
          >
            GitHub
          </a>
        </nav>
      </SheetContent>
    </Sheet>
  )
}
