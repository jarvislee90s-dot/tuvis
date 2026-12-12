import ReactDOM from "react-dom/client";
import i18n from "@/i18n";
import RemoteAppearanceSection from "@/components/settings/RemoteAppearanceSection";

void i18n.changeLanguage("zh").then(() => {
  ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
    <RemoteAppearanceSection />
  );
});
