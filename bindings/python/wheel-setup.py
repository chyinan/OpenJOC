import os

from setuptools import Distribution, setup
from setuptools.command.bdist_wheel import bdist_wheel

class NativeDistribution(Distribution):
    def has_ext_modules(self):
        return True  # place the wheel beneath platlib, never purelib

class NativeWheel(bdist_wheel):
    def get_tag(self):
        platform = os.environ.get("OPENJOC_NATIVE_MACOS_TAG")
        if platform is None:
            _, _, platform = super().get_tag()
        return "py3", "none", platform

setup(distclass=NativeDistribution, cmdclass={"bdist_wheel": NativeWheel})
