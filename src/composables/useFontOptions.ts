import { ref } from "vue";
import { getSystemFonts } from "@api/settings";
import { i18n } from "@language";

/** 字体下拉框的选项：默认字体加上系统已安装的字体。 */
export function useFontOptions() {
  const fontFamilyOptions = ref<{ label: string; value: string }[]>([
    { label: i18n.t("settings.font_family_default"), value: "" },
  ]);
  const fontsLoading = ref(false);

  async function loadSystemFonts() {
    fontsLoading.value = true;
    try {
      const fonts = await getSystemFonts();
      fontFamilyOptions.value = [
        { label: i18n.t("settings.font_family_default"), value: "" },
        ...fonts.map((font) => ({ label: font, value: `'${font}'` })),
      ];
    } catch (e) {
      console.error("Failed to load system fonts:", e);
    } finally {
      fontsLoading.value = false;
    }
  }

  return { fontFamilyOptions, fontsLoading, loadSystemFonts };
}
